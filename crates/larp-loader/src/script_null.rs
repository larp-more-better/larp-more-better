//! Null-object script interpreter guard for build `b99f876b`, ported from
//! TrustNo1/Darner commit `0780476` (`native/crates/darner-loader/src/script_null.rs`,
//! GPL-3.0-or-later). On by default; set `LARP_SCRIPT_NULL=0` to disable.
//!
//! Recovers four classes of script-interpreter null-dereference crashes:
//! 1. Tested method call on a gone object (`+0x3de5cea`) -> answers `0`.
//! 2. Entry read from a missing list (`+0x3de39f1`) -> answers `0`.
//! 3. Field read from a missing object inside `0x3de2550..0x3de9bab` -> answers `0`.
//! 4. Field write to a missing object inside `0x3de2550..0x3de9bab` -> skipped.

use std::fmt;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering::Relaxed};
use windows_sys::Win32::Foundation::EXCEPTION_ACCESS_VIOLATION;
use windows_sys::Win32::System::Diagnostics::Debug::{
    CONTEXT, EXCEPTION_RECORD, ReadProcessMemory, WriteProcessMemory,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

const BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";

/// `mov rdi, [r15] ; mov rcx, rdi ; vzeroupper`: the object's class read.
const READ: (usize, [u8; 9]) = (0x3de_5cea, [0x49, 0x8b, 0x3f, 0x48, 0x89, 0xf9, 0xc5, 0xf8, 0x77]);
/// Where the interpreter goes on after a call: `lea r12, [the steps' table] ; jmp`.
const GO_ON: (usize, [u8; 12]) = (0x3de_5e47, [0x4c, 0x8d, 0x25, 0xb2, 0xda, 0x76, 0x02, 0xe9, 0xd2, 0x37, 0, 0]);
/// `cmp edx, [rax + 8] ; jae ; imul edx, [rax + 16]`: a list's length read, for an entry of it.
const LIST: (usize, [u8; 9]) = (0x3de_39f1, [0x3b, 0x50, 0x08, 0x73, 0x11, 0x0f, 0xaf, 0x50, 0x10]);
/// Where the interpreter goes on after an entry: `add qword ptr [r13], -8 ; jmp`.
const AFTER_LIST: (usize, [u8; 10]) = (0x3de_82f7, [0x49, 0x83, 0x45, 0, 0xf8, 0xe9, 0x24, 0x13, 0, 0]);
/// The script interpreter's own code.
const INTERPRETER: std::ops::Range<usize> = 0x3de_2550..0x3de_9bab;
/// The most arguments a call may have here (the count is a byte of the step).
const MOST_ARGS: u64 = 255;

fn read<const N: usize>(at: usize) -> Option<[u8; N]> {
    if at == 0 {
        return None;
    }
    let mut b = [0u8; N];
    let mut got = 0usize;
    // SAFETY: ReadProcessMemory safely validates target address readability in the current process.
    let ok = unsafe {
        ReadProcessMemory(
            GetCurrentProcess(),
            at as *const _,
            b.as_mut_ptr().cast(),
            N,
            &mut got,
        )
    };
    (ok != 0 && got == N).then_some(b)
}

fn word(base: usize, offset: usize) -> Option<usize> {
    Some(usize::from_le_bytes(read(base.checked_add(offset)?)?))
}

/// The number of the step whose two bytes are `b`, as the interpreter finds it (`+0x3de2671`).
fn step(b: [u8; 2]) -> u16 {
    u16::from_le_bytes(b).wrapping_mul(0x3315)
}

/// Whether the steps at `next` test the one answer of the call before them: a jump on the top of
/// the stack (`0x9f` to `0xa4`), or a small number pushed (`0x21` to `0x2b`, no operands) and a
/// jump on the two compared (`0xa5` to `0xb5`).
fn tests_the_answer(next: [u8; 4]) -> bool {
    match step([next[0], next[1]]) {
        0x9f..=0xa4 => true,
        0x21..=0x2b => (0xa5..=0xb5).contains(&step([next[2], next[3]])),
        _ => false,
    }
}

/// Whether `LARP_SCRIPT_NULL` disables the guard.
fn off(value: Option<&std::ffi::OsStr>) -> bool {
    value.is_some_and(|v| v == "0" || v.eq_ignore_ascii_case("off"))
}

fn turned_off() -> bool {
    off(std::env::var_os("LARP_SCRIPT_NULL").as_deref())
}

/// Where the title is mapped; 0 disables recovery.
static TITLE: AtomicUsize = AtomicUsize::new(0);

/// Lock-free VEH counters: `[calls, lists, field_reads, field_writes, untested_calls]`.
static COUNTS: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
const C_CALL: usize = 0;
const C_LIST: usize = 1;
const C_FIELD_READ: usize = 2;
const C_FIELD_WRITE: usize = 3;
const C_UNTESTED: usize = 4;

/// Last recovered site metadata, written lock-free from the VEH for normal-thread notices.
static LAST_SCRIPT: AtomicU32 = AtomicU32::new(0);
static LAST_AT: AtomicUsize = AtomicUsize::new(0);

#[inline]
fn record_site(kind: usize, script: u32, at: usize) {
    LAST_SCRIPT.store(script, Relaxed);
    LAST_AT.store(at, Relaxed);
    COUNTS[kind].fetch_add(1, Relaxed);
}

/// Snapshot of recovery counts for crash reports or normal-thread logging.
pub(crate) struct Counts([u64; 5]);

fn snapshot() -> Counts {
    Counts(std::array::from_fn(|i| COUNTS[i].load(Relaxed)))
}

impl fmt::Display for Counts {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let [calls, lists, reads, writes, untested] = self.0;
        let script = LAST_SCRIPT.load(Relaxed);
        let at = LAST_AT.load(Relaxed);
        write!(
            f,
            "script null guard (LARP_SCRIPT_NULL): calls={calls} lists={lists} field_reads={reads} field_writes={writes} untested_left={untested} (last script={script:#010x} at={at:#x})"
        )
    }
}

/// Returns a formatted notice for a normal thread to log whenever any counter
/// advances (first 8 of each kind, then every doubling). Never called from VEH.
pub fn script_null_notice() -> Option<String> {
    static SAID: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
    let counts = snapshot();
    let changed = |(said, &n): (&AtomicU64, &u64)| {
        let prev = said.load(Relaxed);
        n > prev && (prev < 8 || n >= 2 * prev)
    };
    if !SAID.iter().zip(&counts.0).any(changed) {
        return None;
    }
    for (said, &n) in SAID.iter().zip(&counts.0) {
        said.store(n, Relaxed);
    }
    Some(counts.to_string())
}

/// Enables null-object script recovery for the title mapped at `base`.
pub fn enable_script_null_guard(blake3_hex: &str, base: usize) -> bool {
    let on = blake3_hex == BUILD
        && !turned_off()
        && read(base + READ.0) == Some(READ.1)
        && read(base + GO_ON.0) == Some(GO_ON.1);
    TITLE.store(if on { base } else { 0 }, Relaxed);
    on
}

/// Attempts recovery for a script-interpreter null access violation.
pub(crate) fn recover(record: &EXCEPTION_RECORD, ctx: &mut CONTEXT) -> bool {
    if record.ExceptionCode != EXCEPTION_ACCESS_VIOLATION {
        return false;
    }
    let title = TITLE.load(Relaxed);
    if title == 0 {
        return false;
    }
    if (ctx.Rip as usize).checked_sub(LIST.0) == Some(title) {
        return recover_list(title, record, ctx);
    }
    if recover_field(title, record, ctx) || recover_write(title, record, ctx) {
        return true;
    }
    if ctx.R15 != 0 {
        return false;
    }
    let Some(base) = (ctx.Rip as usize).checked_sub(READ.0) else { return false };
    base == title && recover_at(base, record, ctx)
}

fn recover_at(base: usize, record: &EXCEPTION_RECORD, ctx: &mut CONTEXT) -> bool {
    if record.NumberParameters != 2
        || record.ExceptionInformation[..2] != [0, 0]
        || ctx.R15 != 0
        || !(1..=MOST_ARGS).contains(&ctx.R14)
        || base == 0
        || base.checked_add(READ.0) != Some(ctx.Rip as usize)
        || read(base + READ.0) != Some(READ.1)
        || read(base + GO_ON.0) != Some(GO_ON.1)
    {
        return false;
    }
    let Some(call) = call_of(ctx) else { return false };
    let (at, script) = (call.at, call.script);
    if !call.tested {
        record_site(C_UNTESTED, script, at);
        return false;
    }
    let top = call.args + 8;
    let mut wrote = 0;
    // SAFETY: the kernel checks the place, which was read above as the script stack's top; the
    // new top is inside the arguments it held.
    let ok = unsafe { WriteProcessMemory(GetCurrentProcess(), ctx.R13 as *mut _, (&raw const top).cast(), 8, &mut wrote) };
    if ok == 0 || wrote != 8 {
        return false;
    }
    ctx.Rbp = call.vm as u64;
    ctx.Rdi = ctx.R14 * 8;
    ctx.Rip = (base + GO_ON.0) as u64;
    record_site(C_CALL, script, at);
    true
}

fn recover_list(base: usize, record: &EXCEPTION_RECORD, ctx: &mut CONTEXT) -> bool {
    if record.NumberParameters != 2
        || record.ExceptionInformation[..2] != [0, 8]
        || ctx.Rax != 0
        || base.checked_add(LIST.0) != Some(ctx.Rip as usize)
        || read(base + LIST.0) != Some(LIST.1)
        || read(base + AFTER_LIST.0) != Some(AFTER_LIST.1)
    {
        return false;
    }
    let place = ctx.Rcx as usize;
    if word(ctx.R13 as usize, 0) != place.checked_add(16) || word(place, 0) != Some(0) {
        return false;
    }
    let program = word(ctx.Rsp as usize, 0x50);
    let script = program.and_then(|p| read(p.checked_add(0x10)?)).map_or(0, u32::from_le_bytes);
    let at = program.and_then(|p| (ctx.Rsi as usize).checked_sub(word(p, 0xe8)?)).unwrap_or(0);
    ctx.Rip = (base + AFTER_LIST.0) as u64;
    record_site(C_LIST, script, at);
    true
}

/// The length of a step's `mov`, `movzx` or `movsx` of a number into `rcx` from `[rcx + rdx + n]`, and `n`.
fn field_read(b: [u8; 5]) -> Option<(u64, usize)> {
    let opcode = match b {
        [0x0f, 0xb6 | 0xb7 | 0xbe | 0xbf, ..] | [0x48, 0x8b, ..] => 2,
        [0x8b, ..] => 1,
        _ => return None,
    };
    match b[opcode..] {
        [0x0c, 0x11, ..] => Some((opcode as u64 + 2, 0)),
        [0x4c, 0x11, n, ..] if n < 0x80 => Some((opcode as u64 + 3, n.into())),
        _ => None,
    }
}

/// The length of a step's `mov` of a number to `[object + field + n]`, `n`, and register pair.
fn field_write(b: [u8; 6]) -> Option<(u64, usize, Holds)> {
    let (opcode, near, far, holds) = match b {
        [0x88, ..] => (1, [0x0c, 0x10], [0x4c, 0x10], Holds::RaxRdx),
        [0x66, 0x42, 0x89, ..] => (3, [0x0c, 0x02], [0x4c, 0x02], Holds::RdxR8),
        [0x42, 0x89, ..] => (2, [0x0c, 0x02], [0x4c, 0x02], Holds::RdxR8),
        [0x4a, 0x89, ..] => (2, [0x14, 0x01], [0x54, 0x01], Holds::RcxR8),
        _ => return None,
    };
    let rest = &b[opcode..];
    if rest[..2] == near {
        return Some((opcode as u64 + 2, 0, holds));
    }
    let n = *rest.get(2)?;
    (rest[..2] == far && n < 0x80).then_some((opcode as u64 + 3, n.into(), holds))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Holds {
    RaxRdx,
    RdxR8,
    RcxR8,
}

fn recover_write(base: usize, record: &EXCEPTION_RECORD, ctx: &mut CONTEXT) -> bool {
    let rip = ctx.Rip as usize;
    if base == 0 || record.NumberParameters != 2 || !rip.checked_sub(base).is_some_and(|at| INTERPRETER.contains(&at)) {
        return false;
    }
    let Some((length, field, holds)) = read(rip).and_then(field_write) else { return false };
    let (object, index) = match holds {
        Holds::RaxRdx => (ctx.Rax, ctx.Rdx),
        Holds::RdxR8 => (ctx.Rdx, ctx.R8),
        Holds::RcxR8 => (ctx.Rcx, ctx.R8),
    };
    if object != 0 || index > 0xffff || record.ExceptionInformation[..2] != [1, index as usize + field] {
        return false;
    }
    if word(ctx.R13 as usize, 0).and_then(|top| word(top.checked_sub(16)?, 0)) != Some(0) {
        return false;
    }
    ctx.Rip += length;
    record_field_site(ctx, C_FIELD_WRITE);
    true
}

fn record_field_site(ctx: &CONTEXT, kind: usize) {
    let program = word(ctx.Rsp as usize, 0x50);
    let script = program.and_then(|p| read(p.checked_add(0x10)?)).map_or(0, u32::from_le_bytes);
    let at = program.and_then(|p| (ctx.Rsi as usize).checked_sub(word(p, 0xe8)?)).unwrap_or(0);
    record_site(kind, script, at);
}

fn recover_field(base: usize, record: &EXCEPTION_RECORD, ctx: &mut CONTEXT) -> bool {
    let rip = ctx.Rip as usize;
    if base == 0 || record.NumberParameters != 2 || ctx.Rcx != 0 || !rip.checked_sub(base).is_some_and(|at| INTERPRETER.contains(&at)) {
        return false;
    }
    let Some((length, field)) = read(rip).and_then(field_read) else { return false };
    if ctx.Rdx > 0xffff || record.ExceptionInformation[..2] != [0, ctx.Rdx as usize + field] {
        return false;
    }
    let top = ctx.Rax as usize;
    if word(ctx.R13 as usize, 0) != Some(top) || top.checked_sub(8).and_then(|place| word(place, 0)) != Some(0) {
        return false;
    }
    ctx.Rip += length;
    record_field_site(ctx, C_FIELD_READ);
    true
}

struct Call {
    vm: usize,
    args: usize,
    script: u32,
    at: usize,
    tested: bool,
}

fn call_of(ctx: &CONTEXT) -> Option<Call> {
    let program = word(ctx.Rsp as usize, 0x50)?;
    let vm = word(ctx.Rsp as usize, 0x58)?;
    let pc = ctx.Rsi as usize;
    if vm.checked_add(0x90)? != ctx.R13 as usize || word(word(vm, 0x48)?, 0)? != pc {
        return None;
    }
    let args = word(vm, 0x90)?.checked_sub(ctx.R14 as usize * 8)?;
    if !args.is_multiple_of(8) || word(args, 0)? != 0 {
        return None;
    }
    Some(Call {
        vm,
        args,
        script: u32::from_le_bytes(read(program.checked_add(0x10)?)?),
        at: pc.checked_sub(word(program, 0xe8)?)?,
        tested: tests_the_answer(read(pc)?),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_steps_that_test_the_answer_count() {
        assert!(tests_the_answer([0x20, 0xa6, 0xc7, 0x7a]));
        assert!(tests_the_answer([0x57, 0x14, 0x45, 0x4c]));
        assert!(!tests_the_answer([0x57, 0x14, 0x57, 0x14]));
        assert!(!tests_the_answer([0, 0, 0x45, 0x4c]));
        assert!(!tests_the_answer([0x45, 0x4c, 0x57, 0x14]));
        assert_eq!((step([0x57, 0x14]), step([0x45, 0x4c]), step([0x20, 0xa6])), (0x23, 0xa9, 0xa0));
    }

    #[test]
    fn on_unless_0() {
        assert!(!off(None));
        assert!(!off(Some("1".as_ref())));
        assert!(off(Some("0".as_ref())));
        assert!(off(Some("off".as_ref())));
    }

    #[test]
    fn a_tested_call_without_an_object_is_answered_and_others_are_left() {
        let gap = GO_ON.0 - READ.0;
        let mut image = vec![0u8; gap + GO_ON.1.len()];
        image[..READ.1.len()].copy_from_slice(&READ.1);
        image[gap..].copy_from_slice(&GO_ON.1);
        let base = image.as_ptr() as usize - READ.0;
        let mut code = [0u8, 0, 0, 0, 0x57, 0x14, 0x45, 0x4c];
        let first = code.as_mut_ptr();
        let pc = first as usize + 4;
        // SAFETY: a byte of `code`, which outlives every call.
        let step = |b: u8| unsafe { std::ptr::write_volatile(first.add(4), b) };
        let mut program = [0usize; 30];
        program[2] = 0x1234_5678;
        program[0xe8 / 8] = first as usize;
        let frame = [pc];
        let stack = [123usize, 0, 7, 8, 9, 10];
        let full = stack.as_ptr().wrapping_add(6) as usize;
        let mut vm = [0usize; 19];
        vm[0x48 / 8] = frame.as_ptr() as usize;
        vm[0x90 / 8] = full;
        let mut rsp = [0usize; 12];
        rsp[0x50 / 8] = program.as_ptr() as usize;
        rsp[0x58 / 8] = vm.as_ptr() as usize;
        // SAFETY: plain numbers, pointers and byte arrays.
        let (mut ctx, mut record): (CONTEXT, EXCEPTION_RECORD) = unsafe { (std::mem::zeroed(), std::mem::zeroed()) };
        ctx.Rip = (base + READ.0) as u64;
        ctx.Rsp = rsp.as_ptr() as u64;
        ctx.R13 = vm.as_mut_ptr().wrapping_add(0x90 / 8) as u64;
        ctx.R14 = 5;
        ctx.Rsi = pc as u64;
        record.ExceptionCode = EXCEPTION_ACCESS_VIOLATION;
        record.NumberParameters = 2;

        step(0);
        assert!(!recover_at(base, &record, &mut ctx));
        step(0x57);
        record.ExceptionInformation[0] = 1;
        assert!(!recover_at(base, &record, &mut ctx));
        record.ExceptionInformation[0] = 0;
        ctx.R14 = 0;
        assert!(!recover_at(base, &record, &mut ctx));
        ctx.R14 = 4;
        assert!(!recover_at(base, &record, &mut ctx));
        ctx.R14 = 5;
        image[gap] ^= 1;
        assert!(!recover_at(base, &record, &mut ctx));
        image[gap] ^= 1;
        // SAFETY: read as the kernel wrote it, if it did.
        let top = || unsafe { std::ptr::read_volatile(vm.as_ptr().add(0x90 / 8)) };
        assert_eq!(top(), full);

        assert!(recover_at(base, &record, &mut ctx));
        assert_eq!(top(), full - 4 * 8);
        assert_eq!((ctx.Rip as usize, ctx.Rbp as usize, ctx.Rsi as usize), (base + GO_ON.0, vm.as_ptr() as usize, pc));
        assert_eq!(stack, [123, 0, 7, 8, 9, 10]);
    }

    #[test]
    fn a_field_s_read_is_known_by_its_bytes() {
        let known = [
            ([0x0f, 0xb6, 0x4c, 0x11, 0x08], (5, 8)),
            ([0x0f, 0xbf, 0x0c, 0x11, 0xe9], (4, 0)),
            ([0x8b, 0x4c, 0x11, 0x18, 0xe9], (4, 0x18)),
            ([0x8b, 0x0c, 0x11, 0xe9, 0], (3, 0)),
            ([0x48, 0x8b, 0x4c, 0x11, 0x18], (5, 0x18)),
            ([0x48, 0x8b, 0x0c, 0x11, 0x48], (4, 0)),
        ];
        assert!(known.iter().all(|&(b, is)| field_read(b) == Some(is)));
        assert!([[0x89, 0x0c, 0x11, 0, 0], [0x8b, 0x14, 0x11, 0, 0], [0x8b, 0x4c, 0x10, 8, 0], [0x8b, 0x4c, 0x11, 0xf8, 0]].iter().all(|&b| field_read(b).is_none()));
    }

    #[test]
    fn a_field_s_write_is_known_by_its_bytes_and_left_out() {
        let known = [
            ([0x88, 0x0c, 0x10, 0xe9, 0, 0], (3, 0, Holds::RaxRdx)),
            ([0x88, 0x4c, 0x10, 0x08, 0x49, 0], (4, 8, Holds::RaxRdx)),
            ([0x66, 0x42, 0x89, 0x0c, 0x02, 0xe9], (5, 0, Holds::RdxR8)),
            ([0x66, 0x42, 0x89, 0x4c, 0x02, 0x18], (6, 0x18, Holds::RdxR8)),
            ([0x42, 0x89, 0x0c, 0x02, 0xe9, 0], (4, 0, Holds::RdxR8)),
            ([0x42, 0x89, 0x4c, 0x02, 0x08, 0xe9], (5, 8, Holds::RdxR8)),
            ([0x4a, 0x89, 0x14, 0x01, 0xe9, 0], (4, 0, Holds::RcxR8)),
            ([0x4a, 0x89, 0x54, 0x01, 0x18, 0xe9], (5, 0x18, Holds::RcxR8)),
        ];
        assert!(known.iter().all(|&(b, is)| field_write(b) == Some(is)));
        assert!([[0x48, 0x89, 0x14, 0x08, 0, 0], [0x48, 0x89, 0x54, 0x08, 8, 0], [0x0f, 0xb6, 0x4c, 0x11, 8, 0]].iter().all(|&b| field_write(b).is_none()));

        const AT: usize = 0x3de_5f4f;
        let image = [0x42u8, 0x89, 0x4c, 0x02, 0x08, 0xe9, 0, 0];
        let base = image.as_ptr() as usize - AT;
        let mut stack = [7usize, 0, 5];
        let top = [stack.as_mut_ptr().wrapping_add(3) as usize];
        // SAFETY: plain numbers, pointers and byte arrays.
        let (mut ctx, mut record): (CONTEXT, EXCEPTION_RECORD) = unsafe { (std::mem::zeroed(), std::mem::zeroed()) };
        ctx.Rip = (base + AT) as u64;
        ctx.R13 = top.as_ptr() as u64;
        ctx.R8 = 0x28;
        record.NumberParameters = 2;
        record.ExceptionInformation[1] = 0x30;
        assert!(!recover_write(base, &record, &mut ctx));
        record.ExceptionInformation[..2].copy_from_slice(&[1, 0x31]);
        assert!(!recover_write(base, &record, &mut ctx));
        record.ExceptionInformation[1] = 0x30;
        ctx.Rdx = 0x1000;
        assert!(!recover_write(base, &record, &mut ctx));
        ctx.Rdx = 0;
        // SAFETY: the middle place of `stack`, which outlives every call.
        let object = |n: usize| unsafe { std::ptr::write_volatile((top[0] - 16) as *mut usize, n) };
        object(1);
        assert!(!recover_write(base, &record, &mut ctx));
        object(0);
        assert!(!recover_write(base + 0x10_0000, &record, &mut ctx) && !recover_write(0, &record, &mut ctx));
        assert_eq!(ctx.Rip as usize, base + AT);
        assert!(recover_write(base, &record, &mut ctx));
        assert_eq!((ctx.Rip as usize, stack), (base + AT + 5, [7, 0, 5]));
    }

    #[test]
    fn a_field_of_an_object_that_is_not_there_is_0() {
        const AT: usize = 0x3de_8e27;
        let mut image = [0x0fu8, 0xb6, 0x4c, 0x11, 0x08, 0xe9, 0, 0];
        let base = image.as_mut_ptr() as usize - AT;
        let mut stack = [7usize, 0];
        let top = [stack.as_mut_ptr().wrapping_add(2) as usize];
        let program = [0usize; 30];
        let mut rsp = [0usize; 12];
        rsp[0x50 / 8] = program.as_ptr() as usize;
        // SAFETY: plain numbers, pointers and byte arrays.
        let (mut ctx, mut record): (CONTEXT, EXCEPTION_RECORD) = unsafe { (std::mem::zeroed(), std::mem::zeroed()) };
        ctx.Rip = (base + AT) as u64;
        ctx.Rsp = rsp.as_ptr() as u64;
        ctx.R13 = top.as_ptr() as u64;
        ctx.Rax = top[0] as u64;
        ctx.Rdx = 0x115;
        record.NumberParameters = 2;

        record.ExceptionInformation = [0; 15];
        assert!(!recover_field(base, &record, &mut ctx));
        record.ExceptionInformation[..2].copy_from_slice(&[1, 0x11d]);
        assert!(!recover_field(base, &record, &mut ctx));
        record.ExceptionInformation[0] = 0;
        ctx.Rcx = 0x1000;
        assert!(!recover_field(base, &record, &mut ctx));
        ctx.Rcx = 0;
        // SAFETY: the last place of `stack`, which outlives every call.
        let object = |n: usize| unsafe { std::ptr::write_volatile((top[0] - 8) as *mut usize, n) };
        object(1);
        assert!(!recover_field(base, &record, &mut ctx));
        object(0);
        ctx.Rax -= 8;
        assert!(!recover_field(base, &record, &mut ctx));
        ctx.Rax += 8;
        assert!(!recover_field(base + 0x10_0000, &record, &mut ctx) && !recover_field(0, &record, &mut ctx));
        assert_eq!(ctx.Rip as usize, base + AT);

        assert!(recover_field(base, &record, &mut ctx));
        assert_eq!((ctx.Rip as usize, ctx.Rcx, stack[0]), (base + AT + 5, 0, 7));
    }

    #[test]
    fn an_entry_of_a_list_that_is_not_there_is_0() {
        let gap = AFTER_LIST.0 - LIST.0;
        let mut image = vec![0u8; gap + AFTER_LIST.1.len()];
        image[..LIST.1.len()].copy_from_slice(&LIST.1);
        image[gap..].copy_from_slice(&AFTER_LIST.1);
        let base = image.as_ptr() as usize - LIST.0;
        let mut stack = [7usize, 0, 3, 9];
        let top = [stack.as_ptr().wrapping_add(3) as usize];
        let mut program = [0usize; 30];
        program[2] = 0x1234_5678;
        let mut rsp = [0usize; 12];
        rsp[0x50 / 8] = program.as_ptr() as usize;
        // SAFETY: plain numbers, pointers and byte arrays.
        let (mut ctx, mut record): (CONTEXT, EXCEPTION_RECORD) = unsafe { (std::mem::zeroed(), std::mem::zeroed()) };
        ctx.Rip = (base + LIST.0) as u64;
        ctx.Rsp = rsp.as_ptr() as u64;
        ctx.R13 = top.as_ptr() as u64;
        ctx.Rcx = stack.as_ptr().wrapping_add(1) as u64;
        ctx.Rdx = 3;
        record.ExceptionCode = EXCEPTION_ACCESS_VIOLATION;
        record.NumberParameters = 2;

        assert!(!recover_list(base, &record, &mut ctx));
        record.ExceptionInformation[1] = 8;
        ctx.Rax = 8;
        assert!(!recover_list(base, &record, &mut ctx));
        ctx.Rax = 0;
        stack[1] = 1;
        std::hint::black_box(&mut stack);
        assert!(!recover_list(base, &record, &mut ctx));
        stack[1] = 0;
        std::hint::black_box(&mut stack);
        image[gap] ^= 1;
        std::hint::black_box(&mut image);
        assert!(!recover_list(base, &record, &mut ctx));
        image[gap] ^= 1;
        std::hint::black_box(&mut image);
        assert_eq!(ctx.Rip as usize, base + LIST.0);

        assert!(recover_list(base, &record, &mut ctx));
        assert_eq!((ctx.Rip as usize, stack), (base + AFTER_LIST.0, [7, 0, 3, 9]));
    }

    #[test]
    fn shipped_title_pe_matches_script_null_sites() {
        let Some(path) = std::env::var_os("LARP_TEST_TITLE_EXE") else { return };
        let bytes = std::fs::read(&path).expect("read title PE");
        let pe = u32::from_le_bytes(bytes[0x3c..0x40].try_into().unwrap()) as usize;
        let sections = u16::from_le_bytes(bytes[pe + 6..pe + 8].try_into().unwrap()) as usize;
        let opt_size = u16::from_le_bytes(bytes[pe + 20..pe + 22].try_into().unwrap()) as usize;
        let sec_base = pe + 24 + opt_size;
        let rva_to_off = |rva: usize| -> usize {
            for i in 0..sections {
                let s = sec_base + i * 40;
                let vsize = u32::from_le_bytes(bytes[s + 8..s + 12].try_into().unwrap()) as usize;
                let vaddr = u32::from_le_bytes(bytes[s + 12..s + 16].try_into().unwrap()) as usize;
                let raw_size = u32::from_le_bytes(bytes[s + 16..s + 20].try_into().unwrap()) as usize;
                let raw_ptr = u32::from_le_bytes(bytes[s + 20..s + 24].try_into().unwrap()) as usize;
                if rva >= vaddr && rva < vaddr + vsize.max(raw_size) {
                    return raw_ptr + (rva - vaddr);
                }
            }
            panic!("RVA {rva:#x} not mapped in PE sections");
        };
        assert_eq!(&bytes[rva_to_off(READ.0)..rva_to_off(READ.0) + READ.1.len()], &READ.1);
        assert_eq!(&bytes[rva_to_off(GO_ON.0)..rva_to_off(GO_ON.0) + GO_ON.1.len()], &GO_ON.1);
        assert_eq!(&bytes[rva_to_off(LIST.0)..rva_to_off(LIST.0) + LIST.1.len()], &LIST.1);
        assert_eq!(&bytes[rva_to_off(AFTER_LIST.0)..rva_to_off(AFTER_LIST.0) + AFTER_LIST.1.len()], &AFTER_LIST.1);
    }
}
