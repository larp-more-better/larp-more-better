//! More recording threads than the title's build has: eight, or what
//! `LARP_SUBRENDER_WORKERS` asks (6 to 8; 5 leaves the title as it is).
//!
//! The title records its parallel render phases on five threads, a count
//! compiled into it: its per-thread data are static arrays of five (by the
//! index byte in the thread's TLS block) or six (by index + flag, the
//! render thread first), addressed from some four thousand instructions,
//! and a setter called off those threads changes all six elements with
//! code written out six times. What is done about each, before the title
//! runs (the arrays first, the count last):
//!
//! 1. Every such array is moved to memory near the image with room behind
//!    it, and every instruction that addresses it is aimed there
//!    (`larp_loader::move_data`, which finds them itself and refuses on
//!    a count the build's table does not give). The first elements stay as
//!    they are laid out, so the title's code for its own five is unchanged.
//! 2. An added thread gets an index byte the build never used
//!    (`larp_game::subrender`, `added`), so its elements lie in that
//!    room, and the title's indexed code serves it as written.
//! 3. The setters that change "all six" are detoured to a thunk that runs
//!    each again for every added element (`larp_loader`, `replay`), from
//!    the first start of the recording threads on.
//! 4. What the title counts or encodes by thread: the count itself, the
//!    index byte a thread is given, the waiter's tag in a task's budget
//!    word (the thread's number, so it stays in four bits), the ranks that
//!    have a page reservation, and the mask of slots its contexts take in
//!    the textures' state records (a byte: eight threads at most). A record
//!    has two pointers for each of five such slots; an added thread's are
//!    kept here, by the record's address (`track_cell`).
//! 5. Arrays inside objects (the particle manager's, the async queue's
//!    events, the render-phase objects' viewports): the object is made
//!    longer and the added elements lie behind its end, or the array is
//!    used at its end. Where the title builds or rewrites an array element
//!    by element, with code written out for five, the added elements are
//!    done right after its last (`larp_loader::call_after`): the same
//!    call, or a copy of the last element where the title makes them alike.
//!
//! Async compute is turned off by the title's own switch: each recording
//! thread would have a second context for it, and the title has twelve
//! track slots for all its contexts (the render thread's and five threads'
//! two each are eleven).
//!
//! After the arrays are moved, a step that fails leaves the title's count
//! at five: the moved arrays alone change nothing it does.

mod lpt;

use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use larp_core::opts::W10Bundle;
use larp_game::subrender::{Act, By, Fill, Subrender, Table};

/// The build's recording threads, and the elements it has by slot.
const BUILT: usize = 5;

struct Live {
    table: &'static Subrender,
    base: usize,
    /// Where each of the table's arrays is now.
    homes: Vec<usize>,
    /// The index bytes of the threads added.
    added: &'static [u8],
}

static LIVE: OnceLock<Live> = OnceLock::new();

/// The element of an added thread (its number among the added ones, its
/// index byte) in an array addressed by `by`.
fn element(by: By, k: usize, index: u8) -> usize {
    match by {
        By::Slot => index as usize + 1,
        By::Worker => index as usize,
        By::Thread | By::Rank => BUILT + k,
    }
}

/// The elements the build has in an array, and the elements it gets.
fn elements(by: By, highest: u8) -> (usize, usize) {
    match by {
        By::Slot => (BUILT + 1, highest as usize + 2),
        By::Worker => (BUILT, highest as usize + 1),
        By::Thread | By::Rank => (BUILT, 16),
    }
}

/// The bytes a moved array gets: every row where it is, and the last one
/// as long as the highest element needs.
fn room(t: &Table, highest: u8) -> usize {
    let (built, all) = elements(t.by, highest);
    t.len - built * t.stride + all * t.stride
}

impl Live {
    /// Calls `each` with the address of every added thread's element in
    /// every row of array `i`, and of the build's last element in that row.
    fn added_elements(&self, i: usize, mut each: impl FnMut(usize, usize)) {
        let t = &self.table.tables[i];
        let (built, _) = elements(t.by, 0);
        for &row in t.rows {
            let first = self.homes[i] + row;
            for (k, &index) in self.added.iter().enumerate() {
                each(first + element(t.by, k, index) * t.stride, first + (built - 1) * t.stride);
            }
        }
    }
}

const TRACK_SHARDS: usize = 64;
const TRACK_TLS_SLOTS: usize = 256;
const SHADOW_TLS_SLOTS: usize = 64;

#[repr(align(64))]
struct TrackShard(
    std::sync::RwLock<Option<std::collections::HashMap<usize, &'static [std::sync::atomic::AtomicU64; 6]>>>,
);

/// The pointers a texture's state record would hold for the queue slots
/// behind the build's five (two for each: `first_use_rec`, `worker_xrec`),
/// by the record's address. A record's cells are never taken away: the
/// title clears a record it allocates, and so are they then.
static TRACK: [TrackShard; TRACK_SHARDS] =
    [const { TrackShard(std::sync::RwLock::new(None)) }; TRACK_SHARDS];

#[inline(always)]
fn track_hash(entry: usize) -> u64 {
    ((entry as u64) >> 4).wrapping_mul(0x9E37_79B9_7F4A_7C15)
}

#[inline(always)]
fn track_shard(entry: usize) -> usize {
    ((track_hash(entry) >> 58) as usize) & (TRACK_SHARDS - 1)
}

thread_local! {
    static TRACK_TLS: std::cell::UnsafeCell<[(usize, *const [std::sync::atomic::AtomicU64; 6]); TRACK_TLS_SLOTS]> =
        const { std::cell::UnsafeCell::new([(0, std::ptr::null()); TRACK_TLS_SLOTS]) };
    static SHADOW_TLS: std::cell::UnsafeCell<[((usize, usize, usize), usize); SHADOW_TLS_SLOTS]> =
        const { std::cell::UnsafeCell::new([((0, 0, 0), 0); SHADOW_TLS_SLOTS]) };
}

/// Where record `entry` keeps pointer `kind` (0, 1) of queue slot `slot`
/// (5 to 7).
extern "C" fn track_cell(entry: usize, slot: usize, kind: usize) -> *const std::sync::atomic::AtomicU64 {
    let at = ((slot - BUILT) * 2 + kind).min(5);
    let tls_idx = ((track_hash(entry) >> 56) as usize) & (TRACK_TLS_SLOTS - 1);
    let cached = TRACK_TLS
        .try_with(|cache| {
            // SAFETY: thread-local cell accessed strictly without re-entrancy.
            let slot_ref = unsafe { &(*cache.get())[tls_idx] };
            if slot_ref.0 == entry && !slot_ref.1.is_null() {
                Some(slot_ref.1)
            } else {
                None
            }
        })
        .ok()
        .flatten();
    if let Some(cells) = cached {
        // SAFETY: `cells` is a `'static` Box::leak pointer to `[AtomicU64; 6]`.
        return unsafe { &(*cells)[at] };
    }
    let shard = &TRACK[track_shard(entry)].0;
    let cells: &'static [std::sync::atomic::AtomicU64; 6] = if let Some(found) = shard
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .and_then(|map| map.get(&entry).copied())
    {
        found
    } else {
        let mut map = shard.write().unwrap_or_else(|e| e.into_inner());
        *map.get_or_insert_with(Default::default)
            .entry(entry)
            .or_insert_with(|| Box::leak(Box::new([const { std::sync::atomic::AtomicU64::new(0) }; 6])))
    };
    let ptr: *const [std::sync::atomic::AtomicU64; 6] = cells;
    let _ = TRACK_TLS.try_with(|cache| {
        // SAFETY: thread-local cell accessed strictly without re-entrancy.
        unsafe { (*cache.get())[tls_idx] = (entry, ptr) };
    });
    &cells[at]
}

/// After the title cleared a record it just allocated (`entry`).
fn track_made(entry: usize, _: usize) {
    let shard = &TRACK[track_shard(entry)].0;
    if let Some(cells) = shard
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .and_then(|map| map.get(&entry))
    {
        for cell in cells.iter() {
            cell.store(0, Ordering::Relaxed);
        }
    }
}

/// A view as the title keeps it (`title_tex_view`): the texture at +8, the
/// range of its last transition at +0x12, its descriptor at +0x18.
#[repr(C, align(16))]
struct View([u8; 32]);

/// An added thread's views of the shadow maps' depth targets, by the row,
/// the thread and the target.
static SHADOW_VIEWS: std::sync::RwLock<Option<std::collections::HashMap<(usize, usize, usize), usize>>> = std::sync::RwLock::new(None);

/// The view of target `index` of the row at `row` for the thread whose
/// index byte is `scaled / 16`. The title's five views of a target differ
/// in nothing but the range each thread writes before it uses its own
/// (they have one descriptor), and a use begins and ends within one call
/// on one thread: an added thread's is a copy of the first thread's, taken
/// again at every use so that it follows the title's making the views anew.
extern "C" fn shadow_view(row: usize, scaled: usize, index: usize) -> usize {
    let key = (row, scaled >> 4, index);
    let tls_idx = (row.wrapping_mul(0x9E37_79B9_7F4A_7C15)
        ^ ((scaled >> 4).wrapping_mul(0x517C_C1B7_2722_0A95))
        ^ index)
        & (SHADOW_TLS_SLOTS - 1);
    let cached = SHADOW_TLS
        .try_with(|cache| {
            // SAFETY: thread-local cell accessed strictly without re-entrancy.
            let slot_ref = unsafe { &(*cache.get())[tls_idx] };
            if slot_ref.0 == key && slot_ref.1 != 0 {
                Some(slot_ref.1)
            } else {
                None
            }
        })
        .ok()
        .flatten();
    let view = cached.unwrap_or_else(|| {
        let known = SHADOW_VIEWS
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .and_then(|map| map.get(&key).copied());
        let addr = known.unwrap_or_else(|| {
            let mut map = SHADOW_VIEWS.write().unwrap_or_else(|e| e.into_inner());
            *map.get_or_insert_with(Default::default)
                .entry(key)
                .or_insert_with(|| Box::leak(Box::new(View([0; 32]))) as *mut View as usize)
        });
        let _ = SHADOW_TLS.try_with(|cache| {
            // SAFETY: thread-local cell accessed strictly without re-entrancy.
            unsafe { (*cache.get())[tls_idx] = (key, addr) };
        });
        addr
    });
    unsafe {
        let first = *((*(row as *const usize) + index * 8) as *const usize);
        std::ptr::copy_nonoverlapping(first as *const u8, view as *mut u8, 32);
    }
    view
}

unsafe extern "C" {
    fn larp_shadow_view_r12();
    fn larp_shadow_view_r15();
    fn larp_track_load_first();
    fn larp_track_store_first();
    fn larp_track_clear_second();
    fn larp_track_load_second();
    fn larp_track_store_second();
    fn larp_track_clear_first();
}

// One routine for each of the six instructions (`track_slots`), called in
// its place: the instruction itself for a slot below five, else the same
// on the cell `track_cell` gives. `larp_track_cell` takes the record,
// the slot and the kind on the stack, returns the cell in rax and keeps
// every other register and the flags; the two that clear keep the flags
// themselves, the others stand before a `test` or a `cmp`.
std::arch::global_asm!(
    "
    .globl larp_track_cell
larp_track_cell:
    pushfq
    push rbp
    mov rbp, rsp
    push rcx
    push rdx
    push r8
    push r9
    push r10
    push r11
    lea rsp, [rsp - 0x80]
    and rsp, -16
    movups [rsp + 0x20], xmm0
    movups [rsp + 0x30], xmm1
    movups [rsp + 0x40], xmm2
    movups [rsp + 0x50], xmm3
    movups [rsp + 0x60], xmm4
    movups [rsp + 0x70], xmm5
    mov rcx, [rbp + 40]
    mov rdx, [rbp + 32]
    mov r8, [rbp + 24]
    call {cell}
    movups xmm0, [rsp + 0x20]
    movups xmm1, [rsp + 0x30]
    movups xmm2, [rsp + 0x40]
    movups xmm3, [rsp + 0x50]
    movups xmm4, [rsp + 0x60]
    movups xmm5, [rsp + 0x70]
    lea rsp, [rbp - 48]
    pop r11
    pop r10
    pop r9
    pop r8
    pop rdx
    pop rcx
    pop rbp
    popfq
    ret

    .globl larp_shadow_view
larp_shadow_view:
    pushfq
    push rbp
    mov rbp, rsp
    push rcx
    push rdx
    push r8
    push r9
    push r10
    push r11
    lea rsp, [rsp - 0x80]
    and rsp, -16
    movups [rsp + 0x20], xmm0
    movups [rsp + 0x30], xmm1
    movups [rsp + 0x40], xmm2
    movups [rsp + 0x50], xmm3
    movups [rsp + 0x60], xmm4
    movups [rsp + 0x70], xmm5
    mov rcx, [rbp + 40]
    mov rdx, [rbp + 32]
    mov r8, [rbp + 24]
    call {view}
    movups xmm0, [rsp + 0x20]
    movups xmm1, [rsp + 0x30]
    movups xmm2, [rsp + 0x40]
    movups xmm3, [rsp + 0x50]
    movups xmm4, [rsp + 0x60]
    movups xmm5, [rsp + 0x70]
    lea rsp, [rbp - 48]
    pop r11
    pop r10
    pop r9
    pop r8
    pop rdx
    pop rcx
    pop rbp
    popfq
    ret

    .globl larp_shadow_view_r12
larp_shadow_view_r12:
    pushfq
    cmp eax, 80
    jae 1f
    mov rax, [rax + rdx]
    mov r12, [rax + rcx*8]
    popfq
    ret
1:  push rdx
    push rax
    push rcx
    call larp_shadow_view
    lea rsp, [rsp + 24]
    mov r12, rax
    popfq
    ret

    .globl larp_shadow_view_r15
larp_shadow_view_r15:
    pushfq
    cmp eax, 80
    jae 1f
    mov rax, [rax + rdx]
    mov r15, [rax + rcx*8]
    popfq
    ret
1:  push rdx
    push rax
    push rcx
    call larp_shadow_view
    lea rsp, [rsp + 24]
    mov r15, rax
    popfq
    ret

    .globl larp_track_load_first
larp_track_load_first:
    cmp edi, 5
    jae 1f
    mov r12, [r13 + rdi*8]
    ret
1:  push rax
    push r13
    push rdi
    push 0
    call larp_track_cell
    lea rsp, [rsp + 24]
    mov r12, [rax]
    pop rax
    ret

    .globl larp_track_store_first
larp_track_store_first:
    cmp edi, 5
    jae 1f
    mov [r13 + rdi*8], r12
    ret
1:  push rax
    push r13
    push rdi
    push 0
    call larp_track_cell
    lea rsp, [rsp + 24]
    mov [rax], r12
    pop rax
    ret

    .globl larp_track_clear_second
larp_track_clear_second:
    pushfq
    cmp edi, 5
    jae 1f
    mov qword ptr [r13 + rdi*8 + 0x28], 0
    popfq
    ret
1:  push rax
    push r13
    push rdi
    push 1
    call larp_track_cell
    lea rsp, [rsp + 24]
    mov qword ptr [rax], 0
    pop rax
    popfq
    ret

    .globl larp_track_load_second
larp_track_load_second:
    cmp r12d, 5
    jae 1f
    mov rbx, [r14 + r12*8 + 0x28]
    ret
1:  push rax
    push r14
    push r12
    push 1
    call larp_track_cell
    lea rsp, [rsp + 24]
    mov rbx, [rax]
    pop rax
    ret

    .globl larp_track_store_second
larp_track_store_second:
    cmp r12d, 5
    jae 1f
    mov [r14 + r12*8 + 0x28], rbx
    ret
1:  push rax
    push r14
    push r12
    push 1
    call larp_track_cell
    lea rsp, [rsp + 24]
    mov [rax], rbx
    pop rax
    ret

    .globl larp_track_clear_first
larp_track_clear_first:
    pushfq
    cmp r12d, 5
    jae 1f
    mov qword ptr [r14 + r12*8], 0
    popfq
    ret
1:  push rax
    push r14
    push r12
    push 0
    call larp_track_cell
    lea rsp, [rsp + 24]
    mov qword ptr [rax], 0
    pop rax
    popfq
    ret
    ",
    cell = sym track_cell,
    view = sym shadow_view,
);

/// `frame_run_render_phases` as it was.
static RUN_PHASES: AtomicUsize = AtomicUsize::new(0);

/// In place of `frame_run_render_phases(list)`, whose first call makes the
/// recording threads: before that call, the added threads' elements of the
/// arrays marked so become copies of the build's last one (which no thread
/// has had for its own yet), their wait semaphores are made, and the
/// setters start to run for them too.
extern "system" fn run_phases(list: usize, b: usize, c: usize, d: usize) -> u64 {
    static FIRST: std::sync::Once = std::sync::Once::new();
    FIRST.call_once(|| {
        let Some(live) = LIVE.get() else { return };
        let s = live.table;
        for (i, t) in s.tables.iter().enumerate() {
            if t.fill == Fill::Copy {
                // SAFETY: elements of an array of ours, `stride` long each;
                // no thread has an added element's index yet.
                live.added_elements(i, |element, last| unsafe {
                    std::ptr::copy_nonoverlapping(last as *const u8, element as *mut u8, t.stride);
                    for &at in t.fix {
                        let pointer = (element + at) as *mut usize;
                        if let Some(inside) = pointer.read().checked_sub(last).filter(|&inside| inside < t.stride) {
                            pointer.write(element + inside);
                        }
                    }
                });
            }
        }
        // SAFETY: the title's own maker of these semaphores, on its render
        // thread; the table of handles is ours, 16 long.
        let create: extern "system" fn(u32) -> usize = unsafe { std::mem::transmute(live.base + s.semaphore_create) };
        live.added_elements(s.wait_semaphores, |element, _| unsafe { (element as *mut usize).write(create(0)) });
        larp_loader::replay_for(live.added);
    });
    larp_hle::modules::placement::on_render_thread_frame();
    // SAFETY: the address the detour stored, of the function's moved start.
    let original: extern "system" fn(usize, usize, usize, usize) -> u64 = unsafe { std::mem::transmute(RUN_PHASES.load(Ordering::Acquire)) };
    let res = original(list, b, c, d);
    render_frame_end();
    res
}

fn render_frame_end() {
    render_frame_end_with(larp_hle::modules::placement::on_render_thread_frame);
}

fn render_frame_end_with(sync_prio: impl FnOnce()) {
    lpt::flush_deferred_wakes();
    sync_prio();
}

/// The function of `reset` as it was.
static RESET: AtomicUsize = AtomicUsize::new(0);

/// In place of the function that sets every element of an array to -1: the
/// function, then the same for the added threads' elements.
extern "system" fn reset(a: usize, b: usize, c: usize, d: usize) -> u64 {
    // SAFETY: the address the detour stored, of the function's moved start.
    let original: extern "system" fn(usize, usize, usize, usize) -> u64 = unsafe { std::mem::transmute(RESET.load(Ordering::Acquire)) };
    let result = original(a, b, c, d);
    if let Some(live) = LIVE.get() {
        let i = live.table.reset.1;
        let stride = live.table.tables[i].stride;
        // SAFETY: elements of an array of ours.
        live.added_elements(i, |element, _| unsafe { std::ptr::write_bytes(element as *mut u8, 0xFF, stride) });
    }
    result
}

/// After call `k` of `built`, whose rcx was `first`: the same for each
/// added thread's element, which lies as far behind the build's last as
/// its index says.
fn built(first: usize, k: usize) {
    let Some(live) = LIVE.get() else { return };
    let built = &live.table.built[k];
    let (count, _) = elements(built.by, 0);
    let rel = i32::from_le_bytes([built.call.bytes[1], built.call.bytes[2], built.call.bytes[3], built.call.bytes[4]]);
    let callee = (live.base + built.call.rva + 5).wrapping_add_signed(rel as isize);
    for &row in built.rows {
        let last = first.wrapping_add_signed(row);
        for (k, &index) in live.added.iter().enumerate() {
            let added = match built.into {
                Some(table) => live.homes[table] + element(built.by, k, index) * built.stride,
                None => last + (element(built.by, k, index) - (count - 1)) * built.stride,
            };
            // SAFETY: an element of an array of ours, or of an object the
            // title allocated as long as `grown` says; the function is the
            // one the title's call names, which takes the element only.
            unsafe {
                match built.act {
                    Act::Call => {
                        let call: extern "system" fn(usize) -> usize = std::mem::transmute(callee);
                        call(added);
                    }
                    Act::Copy => std::ptr::copy_nonoverlapping(last as *const u8, added as *mut u8, built.stride),
                }
            }
        }
    }
}

/// The functions that make and that refresh the slots' viewports, as they
/// were.
static VIEWPORTS_CREATE: AtomicUsize = AtomicUsize::new(0);
static VIEWPORTS_REFRESH: AtomicUsize = AtomicUsize::new(0);

/// The added threads' viewports of the table of seven: allocated if the
/// build's last is and they are not, and its bytes.
fn slot_viewports() {
    let Some(live) = LIVE.get() else { return };
    let v = &live.table.slot_viewports;
    let table = live.homes[v.table] as *mut usize;
    // SAFETY: the table of ours, as long as the highest index needs; the
    // title's allocator, on a thread of the title's.
    unsafe {
        let last = table.add(BUILT + 1).read();
        if last == 0 {
            return;
        }
        let allocate: extern "system" fn(usize) -> usize = std::mem::transmute(live.base + v.allocate);
        for &index in live.added {
            // A thread's slot, and the one after it.
            for entry in [index as usize + 1, index as usize + 2] {
                let mut viewport = table.add(entry).read();
                if viewport == 0 {
                    viewport = allocate(v.size);
                    if viewport == 0 {
                        continue;
                    }
                }
                std::ptr::copy_nonoverlapping(last as *const u8, viewport as *mut u8, v.size);
                table.add(entry).write(viewport);
            }
        }
    }
}

extern "system" fn viewports_create(a: usize, b: usize, c: usize, d: usize) -> u64 {
    // SAFETY: the address the detour stored, of the function's moved start.
    let original: extern "system" fn(usize, usize, usize, usize) -> u64 = unsafe { std::mem::transmute(VIEWPORTS_CREATE.load(Ordering::Acquire)) };
    let result = original(a, b, c, d);
    slot_viewports();
    result
}

extern "system" fn viewports_refresh(a: usize, b: usize, c: usize, d: usize) -> u64 {
    // SAFETY: the address the detour stored, of the function's moved start.
    let original: extern "system" fn(usize, usize, usize, usize) -> u64 = unsafe { std::mem::transmute(VIEWPORTS_REFRESH.load(Ordering::Acquire)) };
    let result = original(a, b, c, d);
    slot_viewports();
    result
}

/// The particle manager's three arrays at its end: (offset, bytes, fill).
fn particle_arrays(s: &Subrender) -> ([(usize, usize, u8); 3], usize) {
    let all = *s.added.iter().max().unwrap_or(&0) as usize + 1;
    let mut at = s.particles.size;
    let arrays = s.particles.arrays.map(|(_, stride, fill)| {
        let array = (at, all * stride, fill);
        at += (all * stride).next_multiple_of(8);
        array
    });
    (arrays, at.next_multiple_of(16))
}

/// The particle manager's constructor as it was.
static PARTICLES: AtomicUsize = AtomicUsize::new(0);

/// In place of the particle manager's constructor: the constructor, then
/// the arrays at the object's end filled as it fills the build's.
extern "system" fn particles(this: usize, b: usize, c: usize, d: usize) -> usize {
    // SAFETY: the address the detour stored, of the function's moved start.
    let original: extern "system" fn(usize, usize, usize, usize) -> usize = unsafe { std::mem::transmute(PARTICLES.load(Ordering::Acquire)) };
    let result = original(this, b, c, d);
    if let Some(live) = LIVE.get() {
        for (at, bytes, fill) in particle_arrays(live.table).0 {
            // SAFETY: the object is allocated as long as these arrays need.
            unsafe { std::ptr::write_bytes((this + at) as *mut u8, fill, bytes) };
        }
    }
    result
}

/// The async queue's length with an event for every slot.
fn async_queue_size(s: &Subrender) -> usize {
    (s.async_queue.events_at + (*s.added.iter().max().unwrap_or(&0) as usize + 2) * 8).next_multiple_of(16)
}

/// In place of the call of the async queue's constructor: the call, then
/// an event for every slot behind the build's six.
extern "system" fn async_queue(this: usize, b: usize, c: usize, d: usize) -> usize {
    let Some(live) = LIVE.get() else { return 0 };
    let q = &live.table.async_queue;
    let rel = i32::from_le_bytes([q.construct.bytes[1], q.construct.bytes[2], q.construct.bytes[3], q.construct.bytes[4]]);
    let target = (live.base + q.construct.rva + 5).wrapping_add_signed(rel as isize);
    // SAFETY: the constructor the title's call names, and its own maker of
    // these events; the object is allocated as long as the events need.
    unsafe {
        let constructor: extern "system" fn(usize, usize, usize, usize) -> usize = std::mem::transmute(target);
        let result = constructor(this, b, c, d);
        let create: extern "system" fn() -> usize = std::mem::transmute(live.base + q.event_create);
        for slot in BUILT + 1..(async_queue_size(live.table) - q.events_at) / 8 {
            ((this + q.events_at + slot * 8) as *mut usize).write(create());
        }
        result
    }
}

/// `mov byte [rax + flag], 1` as the title has it, then the index byte:
/// the thread's number (sil) for the build's five, an added one's from
/// `added`, which are consecutive.
fn index_store_stub(s: &Subrender) -> Vec<u8> {
    let mut stub = s.index_store.old.to_vec();
    stub.extend([0x40, 0x80, 0xFE, BUILT as u8, 0x72, 0x04]); // cmp sil, 5; jb +4
    stub.extend([0x40, 0x80, 0xC6, s.added[0] - BUILT as u8]); // add sil, first - 5
    stub.extend([0x40, 0x88, 0xB0]); // mov [rax + index], sil
    stub.extend((s.index_at as u32).to_le_bytes());
    stub.push(0xC3);
    stub
}

/// `movzx r10d, byte [rax + index]` as the title has it, then the
/// thread's number from an added thread's index byte.
fn tag_stub(s: &Subrender) -> Vec<u8> {
    let mut stub = s.tag_index.old.to_vec();
    stub.extend([0x41, 0x80, 0xFA, s.added[0], 0x72, 0x04]); // cmp r10b, first; jb +4
    stub.extend([0x41, 0x83, 0xEA, s.added[0] - BUILT as u8]); // sub r10d, first - 5
    stub.push(0xC3);
    stub
}

/// Default recording-thread cap on `<= 16`-LP CPUs when `LARP_W10_CPU_SPIKE_FIX=1`
/// (leaves 2 physical cores of headroom for `title-main` + `SubmitThread`/`larp-relay`).
const SPIKE_FIX_SUBRENDER_CAP: usize = 6;
const SMALL_CPU_LP_LIMIT: usize = 16;

fn asked_for(most: usize, logical: usize, bundle: W10Bundle, env_val: Option<&str>) -> Option<usize> {
    match env_val {
        None => {
            let target = if bundle == W10Bundle::SpikeFix && logical <= SMALL_CPU_LP_LIMIT {
                most.min(SPIKE_FIX_SUBRENDER_CAP)
            } else {
                most
            };
            (target > BUILT).then_some(target)
        }
        Some(text) => match text.trim().parse::<usize>() {
            Ok(n) if n == BUILT => None,
            Ok(n) if (BUILT + 1..=most).contains(&n) => Some(n),
            _ => {
                tracing::warn!("recording threads: LARP_SUBRENDER_WORKERS={text} is not {BUILT} to {most}; the title keeps its {BUILT}");
                None
            }
        },
    }
}

/// The recording threads to run, if more than the build's: what
/// `LARP_SUBRENDER_WORKERS` asks for, else `most` (capped to 6 on `<= 16`-LP
/// CPUs when `LARP_W10_CPU_SPIKE_FIX=1`).
fn asked(most: usize) -> Option<usize> {
    let logical = std::thread::available_parallelism().map_or(4, |n| n.get());
    let bundle = larp_core::opts::w10_bundle();
    let env_val = std::env::var("LARP_SUBRENDER_WORKERS").ok();
    let chosen = asked_for(most, logical, bundle, env_val.as_deref());
    if bundle == W10Bundle::SpikeFix && env_val.is_none() && logical <= SMALL_CPU_LP_LIMIT {
        tracing::info!(
            workers = chosen.unwrap_or(BUILT),
            most,
            logical,
            "recording threads: LARP_W10_CPU_SPIKE_FIX active; capped default subrender workers"
        );
    } else if bundle == W10Bundle::BgTame {
        tracing::info!(
            workers = chosen.unwrap_or(BUILT),
            most,
            logical,
            "recording threads: LARP_W10_BG_TAME active; subrender workers left uncapped"
        );
    }
    chosen
}

/// Gives the title in the image at `base` the recording threads
/// [`asked`] says, if it is a build we have the table
/// for. Call before any other hook is placed (a detour's moved
/// instructions would keep an address this aims elsewhere) and before the
/// title runs.
pub fn recording_threads(blake3_hex: &str, base: usize) {
    let lpt_on = larp_core::opts::lpt_phase0x4e_enabled();
    let Some(s) = larp_game::hooks::hooks(blake3_hex).and_then(|h| h.subrender) else {
        tracing::warn!("hook: none for this build (recording threads); the title keeps its {BUILT}");
        return;
    };
    // Eight at most: a recording thread's context takes a bit of a byte.
    let Some(threads) = asked((BUILT + s.added.len().min(larp_loader::MAX_ADDED)).min(8)) else {
        if lpt_on {
            lpt::install(&s.lpt, base, base + s.tables[s.lpt.rank_budget_table].rva, BUILT);
        }
        return;
    };
    if larp_game::async_mask::expand_slots_asked(std::env::var(larp_game::async_mask::EXPAND_SLOTS_ENV).ok().as_deref()) {
        tracing::warn!(
            "recording threads: {}=1 refused: {}",
            larp_game::async_mask::EXPAND_SLOTS_ENV,
            larp_game::async_mask::EXPAND_SLOTS_REFUSED_REASON
        );
    }
    let added = &s.added[..threads - BUILT];
    let Some(tls) = larp_loader::title_tls_index() else {
        tracing::warn!("recording threads: the title's TLS index is not known; the title keeps its {BUILT}");
        return;
    };
    let highest = *s.added.iter().max().unwrap_or(&0);

    // 1. The arrays.
    let moved: Vec<larp_loader::Moved> = s
        .tables
        .iter()
        .map(|t| larp_loader::Moved { rva: t.rva as u32, len: t.len as u32, room: room(t, highest) as u32, sites: t.sites, extra: t.extra, fields: t.fields })
        .collect();
    // SAFETY: the table is for this exact image (its hash), mapped at
    // `base`; no title code has run and no hook is placed.
    let homes = match unsafe { larp_loader::move_data(base, &moved) } {
        Ok(homes) => homes,
        Err(e) => {
            tracing::warn!("recording threads: the title's arrays not moved: {e}; the title keeps its {BUILT}");
            return;
        }
    };
    let sites: u32 = s.tables.iter().map(|t| t.sites).sum();
    tracing::debug!("hook: recording threads: {} arrays moved, {sites} instructions aimed at them", s.tables.len());
    let live = LIVE.get_or_init(|| Live { table: s, base, homes, added });
    for (i, t) in s.tables.iter().enumerate() {
        if t.fill == Fill::Ones {
            // SAFETY: elements of an array of ours.
            live.added_elements(i, |element, _| unsafe { std::ptr::write_bytes(element as *mut u8, 0xFF, t.stride) });
        }
    }

    match place(s, base, tls, threads) {
        Ok(replayed) => {
            tracing::info!(
                "recording threads: {threads} (index bytes {added:?} for the added ones), {replayed} setters reach each; async compute off"
            );
            if lpt_on {
                lpt::install(&s.lpt, base, live.homes[s.lpt.rank_budget_table], threads);
            }
        }
        Err(e) => tracing::warn!("recording threads: {e}; the title keeps its {BUILT}"),
    }
}

/// Steps 3 to 5, the count last: with any of them missing the title keeps
/// its five threads.
fn place(s: &'static Subrender, base: usize, tls: u32, threads: usize) -> Result<usize, String> {
    // SAFETY (every call below): the table is for this exact image (its
    // hash), mapped at `base`; each patch compares the bytes it replaces,
    // each detour decodes the function it is placed in, and no title code
    // runs yet.
    let patch = |what: &str, rva: usize, old: &[u8], new: &[u8]| unsafe {
        larp_loader::patch(base + rva, old, new).map_err(|e| format!("{what} at title+{rva:#x} not patched: {e}"))
    };
    let ends = |starts: &[usize]| -> Result<Vec<(usize, usize)>, String> {
        let rvas: Vec<u32> = starts.iter().map(|&f| f as u32).collect();
        unsafe { larp_loader::function_ends(base, &rvas) }
            .iter()
            .zip(starts)
            .map(|(end, &start)| end.map(|end| (base + start, base + end as usize)).ok_or(format!("title+{start:#x} is no function of the image")))
            .collect()
    };
    let detour = |what: &str, rva: usize, hook: usize, original: &AtomicUsize| -> Result<(), String> {
        let (start, end) = ends(&[rva])?[0];
        unsafe { larp_loader::detour_found(start, end, hook, original) }.map_err(|e| format!("{what} at title+{rva:#x} not placed: {e}"))
    };
    let with_last = |site: &larp_game::subrender::Site, last: &[u8]| -> Vec<u8> {
        let mut new = site.old.to_vec();
        let at = new.len() - last.len();
        new[at..].copy_from_slice(last);
        new
    };

    // 3. The setters.
    larp_loader::replay_bytes(tls, s.flag_at, s.index_at);
    let dirty = LIVE.get().map_or(0, |live| live.homes[s.dirty_words]);
    larp_loader::replay_dirty(std::array::from_fn(|row| dirty + s.tables[s.dirty_words].rows[row]));
    let starts: Vec<usize> = s.replay.iter().map(|&(start, _)| start).collect();
    let functions: Vec<(usize, usize, u32)> = ends(&starts)?.iter().zip(s.replay).map(|(&(start, end), &(_, dirty))| (start, end, dirty)).collect();
    let failed = unsafe { larp_loader::replay_install(&functions) };
    if let Some((at, e)) = failed.first() {
        return Err(format!("{} of {} setters not detoured, the first at {at:#x}: {e}", failed.len(), s.replay.len()));
    }

    // 5. Arrays inside objects, and elements the title constructs.
    let p = &s.particles;
    let (arrays, size) = particle_arrays(s);
    patch("the particle manager's size", p.alloc.rva, p.alloc.old, &with_last(&p.alloc, &(size as u32).to_le_bytes()))?;
    patch("the particle manager's size", p.free.rva, p.free.old, &with_last(&p.free, &(size as u32).to_le_bytes()))?;
    detour("the particle manager's constructor", p.constructor, particles as *const () as usize, &PARTICLES)?;
    for &(rva, array) in p.uses {
        patch("a particle array's offset", rva, &(p.arrays[array].0 as u32).to_le_bytes(), &(arrays[array].0 as u32).to_le_bytes())?;
    }
    let q = &s.async_queue;
    let size = (async_queue_size(s) as u32).to_le_bytes();
    patch("the async queue's size", q.alloc.rva, q.alloc.old, &with_last(&q.alloc, &size))?;
    patch("the async queue's size", q.free.rva, q.free.old, &with_last(&q.free, &size))?;
    unsafe { larp_loader::call_site(base + q.construct.rva, &q.construct.bytes, async_queue as *const () as usize) }
        .map_err(|e| format!("the async queue's constructor call not replaced: {e}"))?;
    for (k, b) in s.built.iter().enumerate() {
        unsafe { larp_loader::call_after(base + b.call.rva, &b.call.bytes, built, k) }
            .map_err(|e| format!("the call at title+{:#x} not replaced: {e}", b.call.rva))?;
    }
    for (site, size) in s.grown {
        patch("an object's size", site.rva, site.old, &with_last(site, &size.to_le_bytes()))?;
    }
    detour("the slot viewports' maker", s.slot_viewports.create, viewports_create as *const () as usize, &VIEWPORTS_CREATE)?;
    detour("the slot viewports' refresh", s.slot_viewports.refresh, viewports_refresh as *const () as usize, &VIEWPORTS_REFRESH)?;
    detour("the reset of an array", s.reset.0, reset as *const () as usize, &RESET)?;

    // 4. Counted or encoded by thread.
    unsafe { larp_loader::call_stub(base + s.tag_index.rva, s.tag_index.old, &tag_stub(s)) }
        .map_err(|e| format!("the waiter's tag at title+{:#x} not patched: {e}", s.tag_index.rva))?;
    unsafe { larp_loader::call_stub(base + s.index_store.rva, s.index_store.old, &index_store_stub(s)) }
        .map_err(|e| format!("the index byte's store at title+{:#x} not patched: {e}", s.index_store.rva))?;
    // Every rank the table of ours has an entry for; the title fills as
    // many as it has threads and the rest stay 0, which is what a rank
    // without an entry gets.
    for bound in &s.rank_bounds {
        patch("a rank bound", bound.rva, bound.old, &with_last(bound, &[(BUILT + s.added.len() - 1) as u8]))?;
    }
    let routines: [unsafe extern "C" fn(); 6] = [
        larp_track_load_first,
        larp_track_store_first,
        larp_track_clear_second,
        larp_track_load_second,
        larp_track_store_second,
        larp_track_clear_first,
    ];
    for (site, routine) in s.track_slots.iter().zip(routines) {
        // `jmp [rip]` and the routine's address: the title's call of the
        // stub goes on into the routine, which returns to the title.
        let mut stub = vec![0xFF, 0x25, 0, 0, 0, 0];
        stub.extend((routine as usize as u64).to_le_bytes());
        unsafe { larp_loader::call_stub(base + site.rva, site.old, &stub) }
            .map_err(|e| format!("a state record's slot at title+{:#x} not patched: {e}", site.rva))?;
    }
    let views: [unsafe extern "C" fn(); 2] = [larp_shadow_view_r12, larp_shadow_view_r15];
    for (site, routine) in s.shadow_views.iter().zip(views) {
        let mut stub = vec![0xFF, 0x25, 0, 0, 0, 0];
        stub.extend((routine as usize as u64).to_le_bytes());
        unsafe { larp_loader::call_stub(base + site.rva, site.old, &stub) }
            .map_err(|e| format!("a shadow map's view at title+{:#x} not patched: {e}", site.rva))?;
    }
    unsafe { larp_loader::call_after(base + s.track_made.rva, &s.track_made.bytes, track_made, 0) }
        .map_err(|e| format!("the state record's clearing at title+{:#x} not replaced: {e}", s.track_made.rva))?;
    patch("the contexts' slot mask", s.context_slots.rva, s.context_slots.old, &with_last(&s.context_slots, &[((1u32 << threads) - 1) as u8]))?;
    detour("frame_run_render_phases", s.run_phases, run_phases as *const () as usize, &RUN_PHASES)?;
    if let Some(switch) = larp_game::async_mask::async_switch_for(threads) {
        patch("async compute's switch", s.async_compute.rva, s.async_compute.old, &with_last(&s.async_compute, &[switch]))?;
    }
    patch("the count", s.count.rva, s.count.old, &with_last(&s.count, &(threads as u32).to_le_bytes()))?;
    Ok(s.replay.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn track_cell_tls_and_track_made_share_and_zero_cells() {
        let entry = 0x1234_5670usize;
        let p0 = track_cell(entry, 5, 0);
        let p1 = track_cell(entry, 5, 0);
        assert_eq!(p0, p1);
        let p_other = track_cell(entry, 7, 1);
        assert_ne!(p0, p_other);
        // SAFETY: `p0` and `p_other` point into the leaked `[AtomicU64; 6]`.
        unsafe {
            (*p0).store(0xDEAD_BEEF, Ordering::Relaxed);
            (*p_other).store(0xCAFE_BABE, Ordering::Relaxed);
        }
        track_made(entry, 0);
        // SAFETY: same leaked cell; `track_made` zeroes in place without moving it.
        unsafe {
            assert_eq!((*p0).load(Ordering::Relaxed), 0);
            assert_eq!((*p_other).load(Ordering::Relaxed), 0);
        }
        assert_eq!(track_cell(entry, 5, 0), p0);
    }

    #[test]
    fn subrender_workers_cap_to_six_under_spike_fix_and_honor_override_and_default_off() {
        // Default OFF: 9b05bec parity (8 workers)
        assert_eq!(asked_for(8, 16, W10Bundle::Off, None), Some(8));
        assert_eq!(asked_for(8, 8, W10Bundle::Off, None), Some(8));

        // Spike fix ON on <= 16-LP CPU: capped to 6
        assert_eq!(asked_for(8, 16, W10Bundle::SpikeFix, None), Some(6));
        assert_eq!(asked_for(8, 12, W10Bundle::SpikeFix, None), Some(6));
        assert_eq!(asked_for(5, 16, W10Bundle::SpikeFix, None), None);

        // Spike fix ON on > 16-LP CPU: uncapped
        assert_eq!(asked_for(8, 24, W10Bundle::SpikeFix, None), Some(8));

        // Explicit LARP_SUBRENDER_WORKERS override always wins
        assert_eq!(asked_for(8, 16, W10Bundle::SpikeFix, Some("8")), Some(8));
        assert_eq!(asked_for(8, 16, W10Bundle::SpikeFix, Some("7")), Some(7));
        assert_eq!(asked_for(8, 16, W10Bundle::SpikeFix, Some("5")), None);
        assert_eq!(asked_for(8, 16, W10Bundle::Off, Some("6")), Some(6));
    }

    #[test]
    fn subrender_workers_stay_eight_under_bg_tame_and_cap_to_six_only_under_spike_fix() {
        use larp_core::opts::resolve_w10_bundle;
        let bg_tame = resolve_w10_bundle(None, Some("1"));
        assert_eq!(bg_tame, W10Bundle::BgTame);
        assert_eq!(asked_for(8, 16, bg_tame, None), Some(8));
        assert_eq!(asked_for(8, 12, bg_tame, None), Some(8));
        assert_eq!(asked_for(8, 16, bg_tame, Some("6")), Some(6));
        assert_eq!(asked_for(8, 16, resolve_w10_bundle(Some("0"), Some("1")), None), Some(8));
        assert_eq!(asked_for(8, 16, resolve_w10_bundle(Some("1"), None), None), Some(6));
        assert_eq!(asked_for(8, 16, resolve_w10_bundle(Some("1"), Some("1")), None), Some(6));
        assert_eq!(asked_for(8, 16, resolve_w10_bundle(None, None), None), Some(8));
    }

    type Cells = &'static [std::sync::atomic::AtomicU64; 6];

    static LEGACY: std::sync::RwLock<Option<std::collections::HashMap<usize, Cells>>> = std::sync::RwLock::new(None);

    fn legacy_cell(entry: usize, slot: usize, kind: usize) -> *const std::sync::atomic::AtomicU64 {
        let at = ((slot - BUILT) * 2 + kind).min(5);
        if let Some(cells) = LEGACY.read().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|map| map.get(&entry)) {
            return &cells[at];
        }
        let mut map = LEGACY.write().unwrap_or_else(|e| e.into_inner());
        let cells = *map
            .get_or_insert_with(Default::default)
            .entry(entry)
            .or_insert_with(|| Box::leak(Box::new([const { std::sync::atomic::AtomicU64::new(0) }; 6])));
        &cells[at]
    }

    fn mix(x: &mut u64) -> u64 {
        *x ^= *x << 13;
        *x ^= *x >> 7;
        *x ^= *x << 17;
        *x
    }

    fn record_address(base: usize, i: usize) -> usize {
        base + i * 0x1d0
    }

    #[test]
    fn every_thread_sees_one_set_of_cells_per_record_through_shards_and_thread_caches() {
        let base = 0x7a00_0000_0000usize;
        let records = 3000;
        let seen: Vec<Vec<usize>> = std::thread::scope(|scope| {
            let workers: Vec<_> = (0..16u64)
                .map(|t| {
                    scope.spawn(move || {
                        let mut rng = 0x9e37_79b9_7f4a_7c15u64 ^ (t + 1).wrapping_mul(0xd1b5_4a32_d192_ed03);
                        let mut firsts = vec![0usize; records];
                        for _ in 0..40_000 {
                            let i = (mix(&mut rng) % records as u64) as usize;
                            let slot = BUILT + (mix(&mut rng) % 3) as usize;
                            let kind = (mix(&mut rng) & 1) as usize;
                            let cell = track_cell(record_address(base, i), slot, kind) as usize;
                            let first = cell - (((slot - BUILT) * 2 + kind).min(5)) * 8;
                            assert!(firsts[i] == 0 || firsts[i] == first, "record {i} moved on thread {t}");
                            firsts[i] = first;
                        }
                        for (i, first) in firsts.iter_mut().enumerate() {
                            *first = track_cell(record_address(base, i), BUILT, 0) as usize;
                        }
                        firsts
                    })
                })
                .collect();
            workers.into_iter().map(|w| w.join().unwrap()).collect()
        });
        for firsts in &seen[1..] {
            assert_eq!(firsts, &seen[0]);
        }
        let mut distinct = seen[0].clone();
        distinct.sort_unstable();
        distinct.dedup();
        assert_eq!(distinct.len(), records);
    }

    #[test]
    fn records_sharing_a_thread_cache_slot_keep_their_own_cells() {
        let tls_index = |entry: usize| ((track_hash(entry) >> 56) as usize) & (TRACK_TLS_SLOTS - 1);
        let a = 0x5100_0000_0010usize;
        let b = (1..1_000_000usize)
            .map(|k| a + k * 16)
            .find(|&b| tls_index(b) == tls_index(a))
            .unwrap();
        let pa = track_cell(a, 6, 1);
        let pb = track_cell(b, 6, 1);
        assert_ne!(pa, pb);
        for _ in 0..4 {
            assert_eq!(track_cell(a, 6, 1), pa);
            assert_eq!(track_cell(b, 6, 1), pb);
        }
        assert_eq!(legacy_cell(a, 6, 1), legacy_cell(a, 6, 1));
    }

    fn contention(lookup: fn(usize, usize, usize) -> *const std::sync::atomic::AtomicU64, threads: usize, base: usize) -> (f64, u64) {
        const BATCH: usize = 256;
        const BATCHES: usize = 2_000;
        let records = 2048;
        for i in 0..records {
            lookup(record_address(base, i), BUILT, 0);
        }
        let begin = std::sync::Barrier::new(threads);
        let started = std::time::Instant::now();
        let mut samples: Vec<u64> = std::thread::scope(|scope| {
            let workers: Vec<_> = (0..threads)
                .map(|t| {
                    let begin = &begin;
                    scope.spawn(move || {
                        let mut rng = 0x2545_f491_4f6c_dd1du64 ^ (t as u64 + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15);
                        let mut fresh = base + 0x1000_0000 + t * 0x100_0000;
                        let mut lat = Vec::with_capacity(BATCHES);
                        let mut sink = 0usize;
                        begin.wait();
                        for _ in 0..BATCHES {
                            let at = std::time::Instant::now();
                            for n in 0..BATCH {
                                let r = mix(&mut rng);
                                let entry = if n == 0 && r % 4 == 0 {
                                    fresh += 0x40;
                                    fresh
                                } else if r % 8 < 6 {
                                    record_address(base, (r >> 8) as usize % 64 + t * 64 % records)
                                } else {
                                    record_address(base, (r >> 8) as usize % records)
                                };
                                sink ^= lookup(entry, BUILT + (r >> 40) as usize % 3, (r >> 50) as usize & 1) as usize;
                            }
                            lat.push(at.elapsed().as_nanos() as u64);
                        }
                        std::hint::black_box(sink);
                        lat
                    })
                })
                .collect();
            workers.into_iter().flat_map(|w| w.join().unwrap()).collect()
        });
        let secs = started.elapsed().as_secs_f64();
        samples.sort_unstable();
        let p99 = samples[samples.len() * 99 / 100];
        ((threads * BATCHES * BATCH) as f64 / secs, p99)
    }

    #[test]
    #[ignore]
    fn track_lookup_contention_against_the_single_lock() {
        if std::env::var("S2_BENCH").as_deref() != Ok("1") {
            return;
        }
        for threads in [1usize, 4, 8, 16] {
            for round in 0..3 {
                let base = 0x6000_0000_0000usize + (threads * 8 + round) * 0x10_0000_0000;
                let (legacy_ops, legacy_p99) = contention(legacy_cell, threads, base);
                let (sharded_ops, sharded_p99) = contention(|e, s, k| track_cell(e, s, k), threads, base + 0x8_0000_0000);
                println!(
                    "TRACK threads={threads} round={round} single_lock={:.2}Mops/s p99_batch256={}ns sharded_tls={:.2}Mops/s p99_batch256={}ns",
                    legacy_ops / 1e6,
                    legacy_p99,
                    sharded_ops / 1e6,
                    sharded_p99
                );
            }
        }
    }
}
