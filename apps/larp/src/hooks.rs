//! Hooks in the title's own code, placed before it runs: the table for
//! the build is `larp_game::hooks`, the detours are the loader's, and
//! what a hook learns goes to the graphics side.

use std::sync::atomic::{AtomicUsize, Ordering};

/// Patches the title's constant buffer uploads in the image at `base` to
/// allocate on 256 bytes of the transient pool, if it is a build we have
/// them for (`larp_game::hooks::Hooks::constant_alignments`): a table's
/// constant view in the fed graphics heap is then on 256 bytes of its card
/// buffer, and bound where it is with no copy where no heap view reads it
/// (`larp_gpu`'s `draw::table_constants`). Without them such a view is
/// copied into the list's scratch memory there, as any view off 256 bytes
/// is. Call before the title runs.
pub fn constant_uploads(blake3_hex: &str, base: usize) {
    let Some(hooks) = larp_game::hooks::hooks(blake3_hex).filter(|h| !h.constant_alignments.is_empty()) else {
        tracing::warn!("hook: none for this build (constant buffer uploads): tables' constant views are copied");
        return;
    };
    let placed = hooks
        .constant_alignments
        .iter()
        // SAFETY: the table is for this exact image (its hash), mapped at
        // `base`, and no title code runs yet; `mov r8d, 10h` becomes
        // `mov r8d, 100h`.
        .filter(|&&rva| match unsafe {
            larp_loader::patch(base + rva, &[0x41, 0xB8, 0x10, 0, 0, 0], &[0x41, 0xB8, 0, 1, 0, 0])
        } {
            Ok(()) => true,
            Err(e) => {
                tracing::warn!("hook: constant alignment at title+{rva:#x} not patched: {e}");
                false
            }
        })
        .count();
    tracing::debug!(
        "hook: {placed} of {} constant buffer uploads allocate on 256 bytes of the transient pool (bound in place)",
        hooks.constant_alignments.len()
    );
}

/// Whether the title is in its mode without an audio output, as the last
/// [`audio_output_mode`] saw it.
static AUDIO_NO_OUTPUT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Entered at `aud_engine_set_no_output_q(engine, on)`: says when the title
/// gives up on an audio output, and when it has one again after that.
unsafe extern "C" fn audio_output_mode(regs: *mut larp_loader::callhook::Regs) {
    // SAFETY: the thunk passes its saved registers.
    let on = unsafe { (*regs).rdx } & 0xFF != 0;
    let was = AUDIO_NO_OUTPUT.swap(on, Ordering::Relaxed);
    if on && !was {
        tracing::warn!(
            "audio: the title found no audio output it could use and runs without sound (it may stay silent until the playback device changes or the game restarts)"
        );
    } else if !on && was {
        tracing::info!("audio: the title has an output again");
    }
}

/// Points the early return of the title's audio mix, taken when it has no
/// output stream, at the function's own exit that gives the stream
/// manager's lock back, and says when the title runs without an output
/// (`larp_game::hooks::AudioMixUnlock`), if it is a build we have them
/// for. Without the first, once the title's setup of the playback device
/// has failed the audio thread waits for the lock forever and the title
/// breaks when an effect command buffer is full. Call before the title
/// runs.
pub fn audio_mix_unlock(blake3_hex: &str, base: usize) {
    let Some(p) = larp_game::hooks::hooks(blake3_hex).and_then(|h| h.audio_mix_unlock.as_ref()) else {
        tracing::warn!(
            "hook: none for this build (audio mix lock): without a playback device the title's audio stalls and it breaks"
        );
        return;
    };
    let f = &p.no_output;
    // SAFETY: the table is for this exact image (its hash), mapped at
    // `base`, and no title code runs yet; `hook_entry` checks the prologue,
    // which is whole instructions without a relative operand.
    if let Err(e) = unsafe { larp_loader::callhook::hook_entry(base + f.rva, f.entry, audio_output_mode) } {
        tracing::warn!("hook: audio output mode not watched: {e}");
    }
    // SAFETY: the table is for this exact image (its hash), mapped at
    // `base`; a read of its code.
    let tail = unsafe { std::slice::from_raw_parts((base + p.tail) as *const u8, p.tail_bytes.len()) };
    if tail != p.tail_bytes {
        tracing::warn!(
            "hook: audio mix lock not patched: the unlocking exit at title+{:#x} is {tail:02x?}, expected {:02x?}",
            p.tail,
            p.tail_bytes
        );
        return;
    }
    let Some(new) = p.patched() else {
        tracing::warn!("hook: audio mix lock not patched: the unlocking exit is out of a jump's reach");
        return;
    };
    // SAFETY: as above, and no title code runs yet; a `je rel32` becomes
    // one of the same length to another exit of the same function.
    match unsafe { larp_loader::patch(base + p.rva, &p.bytes, &new) } {
        Ok(()) => tracing::debug!("hook: the audio mix gives the stream lock back when it has no output stream"),
        Err(e) => tracing::warn!("hook: audio mix lock at title+{:#x} not patched: {e}", p.rva),
    }
}

/// Computes the 2 MiB-aligned UI memory pool size for two 3840x2160 legacy UI
/// surfaces plus two `w x h` RGBA8 64 KiB-tiled (`SW_64KB_D_X`, 128x128 px/tile)
/// UI targets. The title asserts at `+0x247AF2D` that at most `0x1FFFFF` bytes
/// remain unused in this pool (Issues #7 & #14).
pub fn ui_pool_bytes_for(w: u32, h: u32) -> u32 {
    ui_pool_bytes_for_layout((3840, 2160), (w, h))
}

pub(crate) fn ui_pool_bytes_for_layout(legacy: (u32, u32), output: (u32, u32)) -> u32 {
    let surface_64k = |(width, height): (u32, u32)| -> u64 {
        u64::from(width.div_ceil(128)) * u64::from(height.div_ceil(128)) * 65_536
    };
    let total = surface_64k(legacy) * 2 + surface_64k(output) * 2;
    total.next_multiple_of(2 << 20) as u32
}

const RETAIL_BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";

/// The settings collection's copy (`0x1D70750`), which every settings store
/// goes through (the init's apply, the runtime updates, the backups): its
/// last store of the video block and the `vzeroupper` after it (11 bytes).
/// The video settings start at collection `+0x450`, so the legacy UI flag is
/// at `+0x638` (settings `+0x1E8`, byte), the legacy UI size at
/// `+0x63C/+0x640` (`+0x1EC/+0x1F0`) and the output size at `+0x654/+0x658`
/// (`+0x204/+0x208`).
const SETTINGS_COPY: u32 = 0x01d7_0b98;
const STOCK_SETTINGS_COPY: &str = "9d8829e6720f7624fd7004b8905ccfd6e1d9c6610ec186100f8350e091344038";
const SETTINGS_COPY_LEN: usize = 11;
/// Padding (`int3`, 60 bytes from `0x55FF284`) between two functions, inside
/// the mapped code.
const SETTINGS_CAVE: u32 = 0x055f_f285;
const SETTINGS_CAVE_LEN: usize = 59;

/// Our code for the cave: the copy's store (as `vmovdqu`, the same store),
/// then the three settings as Series S has them, with `output` as the output,
/// and the jump back after the patched site.
fn settings_cave_bytes(base: usize, output: (u32, u32), legacy: (u32, u32), stage: Option<usize>) -> anyhow::Result<Vec<u8>> {
    let pair = |w: u32, h: u32| (u64::from(h) << 32 | u64::from(w)).to_le_bytes();
    let mut cave = Vec::with_capacity(SETTINGS_CAVE_LEN);
    cave.extend_from_slice(&[0xc5, 0xfe, 0x7f, 0x86, 0x38, 0x06, 0, 0]); // vmovdqu [rsi+0x638], ymm0
    cave.extend_from_slice(&[0xc6, 0x86, 0x38, 0x06, 0, 0, 0x01]); // mov byte [rsi+0x638], 1
    if let Some(stage) = stage {
        // The same aligned pair is read by the redirected UI-size references.
        // Keeping one source of truth permits a later frame-boundary update.
        cave.extend_from_slice(&[0x48, 0x8b, 0x05]); // mov rax, [rip + disp32]
        let next = base + SETTINGS_CAVE as usize + cave.len() + 4;
        let displacement = i32::try_from(stage as i64 - next as i64)?;
        cave.extend_from_slice(&displacement.to_le_bytes());
    } else {
        cave.extend_from_slice(&[0x48, 0xb8]); // mov rax, legacy size
        cave.extend_from_slice(&pair(legacy.0, legacy.1));
    }
    cave.extend_from_slice(&[0x48, 0x89, 0x86, 0x3c, 0x06, 0, 0]); // mov [rsi+0x63c], rax
    cave.extend_from_slice(&[0x48, 0xb8]); // mov rax, output size
    cave.extend_from_slice(&pair(output.0, output.1));
    cave.extend_from_slice(&[0x48, 0x89, 0x86, 0x54, 0x06, 0, 0]); // mov [rsi+0x654], rax
    cave.extend_from_slice(&[0xc5, 0xf8, 0x77]); // vzeroupper
    let back = i64::from(SETTINGS_COPY) + SETTINGS_COPY_LEN as i64 - (i64::from(SETTINGS_CAVE) + cave.len() as i64 + 5);
    cave.push(0xe9); // jmp back
    cave.extend_from_slice(&i32::try_from(back)?.to_le_bytes());
    anyhow::ensure!(cave.len() <= SETTINGS_CAVE_LEN, "settings cave code too long");
    Ok(cave)
}

/// `jmp cave` and NOPs over the copy's last store.
fn settings_copy_bytes() -> anyhow::Result<[u8; SETTINGS_COPY_LEN]> {
    let mut site = [0x90; SETTINGS_COPY_LEN];
    site[0] = 0xe9;
    let to = i64::from(SETTINGS_CAVE) - (i64::from(SETTINGS_COPY) + 5);
    site[1..5].copy_from_slice(&i32::try_from(to)?.to_le_bytes());
    Ok(site)
}

/// Replace the allocator's `mov ecx, immediate` with a read of a mutable
/// size. The call stub preserves flags and has the same net stack effect.
fn ui_pool_load_stub(address: usize) -> Vec<u8> {
    let mut code = vec![0x48, 0xb9]; // mov rcx, address
    code.extend_from_slice(&(address as u64).to_le_bytes());
    code.extend_from_slice(&[0x8b, 0x09, 0xc3]); // mov ecx, [rcx]; ret
    code
}

/// Darner's native output profile (GPL-3.0-or-later). Verify the mode, scale
/// and pool together before changing the mapped image or starting title threads.
pub unsafe fn ultrawide_output(hash: &str, base: usize, series_s: bool, output: (u32, u32), legacy: (u32, u32)) -> anyhow::Result<()> {
    anyhow::ensure!(hash == RETAIL_BUILD, "unsupported build for native ultrawide output");
    let mode = base + 0x0615_c100;
    let scale = base + 0x028f_1e7e;
    let (pool, stock_pool) = if series_s {
        (base + 0x0247_ad45, [0xb8, 0, 0, 0x20, 5])
    } else {
        (base + 0x0247_ad4a, [0xb9, 0, 0, 0, 4])
    };
    // SAFETY: the caller holds the mapped retail image, identified above.
    unsafe {
        let stock_mode = (mode as *const [u8; 16]).read_unaligned();
        anyhow::ensure!(blake3::hash(&stock_mode).to_hex().as_str() ==
            "abfb5438d8153b6a0b8d08f33f4f0066e5383925b55aacc5f669131f3f51d4cf", "unexpected SDR mode");
        let stock_scale = (2.0f32 / 3.0).to_le_bytes();
        anyhow::ensure!((scale as *const [u8; 4]).read_unaligned() == stock_scale, "unexpected temporal scale");
        anyhow::ensure!((pool as *const [u8; 5]).read_unaligned() == stock_pool, "unexpected UI pool");
        let copy = base + SETTINGS_COPY as usize;
        let cave = base + SETTINGS_CAVE as usize;
        let stock_copy = (copy as *const [u8; SETTINGS_COPY_LEN]).read_unaligned();
        anyhow::ensure!(blake3::hash(&stock_copy).to_hex().as_str() == STOCK_SETTINGS_COPY, "unexpected settings copy");
        let code = settings_cave_bytes(base, output, legacy, crate::hud_virtual::stage_address())?;
        let jump = settings_copy_bytes()?;
        anyhow::ensure!((cave as *const [u8; SETTINGS_CAVE_LEN]).read_unaligned() == [0xcc; SETTINGS_CAVE_LEN], "unexpected settings padding");
        let mut new_mode = stock_mode;
        new_mode[..4].copy_from_slice(&output.0.to_le_bytes());
        new_mode[4..8].copy_from_slice(&output.1.to_le_bytes());
        let mut new_pool = stock_pool;
        new_pool[1..].copy_from_slice(&ui_pool_bytes_for_layout(legacy, output).to_le_bytes());
        larp_loader::patch(cave, &[0xcc; SETTINGS_CAVE_LEN][..code.len()], &code)?;
        larp_loader::patch(copy, &stock_copy, &jump)?;
        larp_loader::patch(mode, &stock_mode, &new_mode)?;
        larp_loader::patch(scale, &stock_scale, &1.0f32.to_le_bytes())?;
        if let Some(address) = crate::hud_virtual::pool_address() {
            // A live resize may temporarily need the previous layout's pool.
            // The title's assert assumes the pool is within 2 MiB of the
            // exact current allocation, which is not true if it has grown.
            let check = base + 0x0247_af2b;
            let stock_check = [0x76, 0x01];
            let oversized_ok = [0xeb, 0x01];
            anyhow::ensure!((check as *const [u8; 2]).read_unaligned() == stock_check, "unexpected UI pool size check");
            // SAFETY: the aligned writable word belongs to our HUD storage;
            // the stub is installed before title threads start.
            (address as *mut std::sync::atomic::AtomicU32)
                .write(std::sync::atomic::AtomicU32::new(ui_pool_bytes_for_layout(legacy, output)));
            larp_loader::call_stub(pool, &stock_pool, &ui_pool_load_stub(address))?;
            larp_loader::patch(check, &stock_check, &oversized_ok)?;
        } else {
            larp_loader::patch(pool, &stock_pool, &new_pool)?;
        }
    }
    Ok(())
}

/// Patches the Series X (`+0x247AD4A`) and Series S (`+0x247AD45`) UI memory
/// pool sizes in the retail build when a custom output resolution is requested,
/// preventing the `+0x247AF2D` (`exit -2147483645`) assert at `System Init`.
pub fn ui_pool_for_resolution(blake3_hex: &str, base: usize, series_s: bool, (w, h): (u32, u32)) {
    const UI_POOL_X: usize = 0x0247_AD4A; // mov ecx, 0x04000000 (64 MiB)
    const UI_POOL_S: usize = 0x0247_AD45; // mov eax, 0x05200000 (82 MiB)
    if blake3_hex != RETAIL_BUILD {
        return;
    }
    // Stock Series X @ 3840x2160 (legacy flag 0) and Stock Series S @ 1920x1080 need no patch.
    if (!series_s && (w, h) == (3840, 2160)) || (series_s && (w, h) == (1920, 1080)) {
        return;
    }
    let pool = ui_pool_bytes_for(w, h);
    let bytes = pool.to_le_bytes();
    let (rva, expected, replacement) = if series_s {
        (
            UI_POOL_S,
            [0xB8, 0x00, 0x00, 0x20, 0x05],
            [0xB8, bytes[0], bytes[1], bytes[2], bytes[3]],
        )
    } else {
        (
            UI_POOL_X,
            [0xB9, 0x00, 0x00, 0x00, 0x04],
            [0xB9, bytes[0], bytes[1], bytes[2], bytes[3]],
        )
    };
    // SAFETY: verified retail build hash and exact stock opcode bytes before patching.
    match unsafe { larp_loader::patch(base + rva, &expected, &replacement) } {
        Ok(()) => {
            tracing::info!(
                width = w,
                height = h,
                pool_mb = pool >> 20,
                "hook: UI memory pool patched for custom resolution"
            );
            println!(
                "resolution     UI memory pool adjusted to {} MiB for {w}x{h}",
                pool >> 20
            );
        }
        Err(e) => {
            tracing::warn!("hook: UI pool at title+{rva:#x} not patched: {e}");
        }
    }
}

#[cfg(test)]
mod ui_pool_tests {
    use super::{SETTINGS_CAVE, settings_cave_bytes, ui_pool_bytes_for, ui_pool_bytes_for_layout};

    #[test]
    fn settings_copy_reads_the_shared_hud_size() {
        let base = 0x1_4000_0000usize;
        let stage = base + 0x0800_0000;
        let cave = settings_cave_bytes(base, (3440, 1440), (5160, 2160), Some(stage)).unwrap();
        let load = cave.windows(3).position(|bytes| bytes == [0x48, 0x8b, 0x05]).unwrap();
        let displacement = i32::from_le_bytes(cave[load + 3..load + 7].try_into().unwrap());
        let next = base + SETTINGS_CAVE as usize + load + 7;
        assert_eq!(next.checked_add_signed(displacement as isize), Some(stage));
    }

    #[test]
    fn ui_pool_matches_known_console_and_1440p_sizes() {
        assert_eq!(ui_pool_bytes_for(1920, 1080), 0x0520_0000); // 82 MiB (exact Series S stock)
        assert_eq!(ui_pool_bytes_for(2560, 1440), 0x05E0_0000); // 94 MiB (exact Darner 1440p)
        assert_eq!(ui_pool_bytes_for(3840, 2160), 0x0800_0000); // 128 MiB (exact Darner 4K S)
        assert_eq!(ui_pool_bytes_for(1664, 936), 0x04E0_0000); // 78 MiB
        assert_eq!(ui_pool_bytes_for(1280, 720), 0x0480_0000); // 72 MiB
        assert_eq!(ui_pool_bytes_for_layout((5160, 2160), (3440, 1440)), 128 << 20);
        assert_eq!(ui_pool_bytes_for_layout((3840, 2160), (3440, 1440)), 106 << 20);
        assert_eq!(ui_pool_bytes_for_layout((7680, 2160), (5120, 1440)), 188 << 20);
        assert_eq!(ui_pool_bytes_for_layout((3840, 2160), (5120, 1440)), 124 << 20);
    }
}

/// The write-combined heap's size given to the title in place of the
/// console's: the most its allocator's u32 offsets hold, on the heap's
/// 2 MiB pages.
const WC_HEAP: u64 = 0xF000_0000;
/// The alias pool's pages given to the title in place of the console's
/// (2 GiB): the title turns the count into bytes in 32 bits.
const ALIAS_PAGES: u32 = 0x8000;

/// `xmem_extheap_alloc_vfn` and `xmem_extheap_free_vfn` as they were.
static WC_HEAP_ALLOC: AtomicUsize = AtomicUsize::new(0);
static WC_HEAP_FREE: AtomicUsize = AtomicUsize::new(0);

/// In place of `xmem_extheap_alloc_vfn(allocator, size, align)`: the
/// function as it was, then the pages of what it handed out are committed
/// if the allocator is the write-combined heap's (`larp_gpu::wcdemand`).
extern "system" fn wc_heap_alloc(allocator: u64, size: u64, align: u64) -> u64 {
    // SAFETY: the function as it was, with its arguments.
    let original: extern "system" fn(u64, u64, u64) -> u64 =
        unsafe { std::mem::transmute(WC_HEAP_ALLOC.load(Ordering::Acquire)) };
    let at = original(allocator, size, align);
    larp_hle::wcdemand::allocated(allocator as usize, at as usize, size as usize);
    at
}

/// In place of `xmem_extheap_free_vfn(allocator, address)`: the pages only
/// this allocation holds are given back, then the function as it was.
extern "system" fn wc_heap_free(allocator: u64, at: u64) -> u64 {
    larp_hle::wcdemand::freeing(allocator as usize, at as usize);
    // SAFETY: the function as it was, with its arguments; its `rax` is passed back.
    let original: extern "system" fn(u64, u64) -> u64 =
        unsafe { std::mem::transmute(WC_HEAP_FREE.load(Ordering::Acquire)) };
    original(allocator, at)
}

/// Gives the title's write-combined heap and its alias pool room past the
/// console's (`larp_game::hooks::Capacities`), in the image at `base`,
/// if it is a build we have them for. Both are sized for the console's
/// memory, by the model the title sees, and the title stops at a break
/// when its render targets do not fit: at the render sizes and quality
/// options this host is given they do not (the pool's placer wanted 811
/// and 1293 MiB of its 710; the heap had no range for a target of the
/// output's size). Here neither size is memory: the heap is a reservation
/// committed as the title allocates from it (`larp_gpu::wcdemand`), and
/// the pool's pages are a section never committed, its targets and buffers
/// on the card only (`larp_gpu::regions`).
///
/// The pool's page numbers lie in a table in the image with room for 1 GiB
/// of pages, so the table moves to memory of ours near the image and the
/// four instructions that address it are aimed there; without that the
/// pool keeps the console's size. Call before the title runs.
pub fn capacities(blake3_hex: &str, base: usize) {
    let Some(c) = larp_game::hooks::hooks(blake3_hex).and_then(|h| h.capacities.as_ref()) else {
        tracing::warn!("hook: none for this build (capacities): the write-combined heap and the alias pool are the console's");
        return;
    };
    larp_hle::title_wc_heap(base + c.wc_heap_allocator);
    // The heap committed as it is used: both entries hooked, or the heap
    // stays the title's own commit (at the size patched below).
    let entries = [
        ("xmem_extheap_alloc_vfn", c.wc_heap_alloc, wc_heap_alloc as *const () as usize, &WC_HEAP_ALLOC),
        ("xmem_extheap_free_vfn", c.wc_heap_free, wc_heap_free as *const () as usize, &WC_HEAP_FREE),
    ];
    // SAFETY: the image is mapped at `base`; each entry's bytes are read.
    let differs = entries
        .iter()
        .find(|(_, f, ..)| unsafe { std::slice::from_raw_parts((base + f.rva) as *const u8, f.entry.len()) } != f.entry);
    match differs {
        Some((name, f, ..)) => tracing::warn!("hook: {name} at title+{:#x} is not the code the table names", f.rva),
        None => {
            // SAFETY: the table is for this exact image (its hash), mapped at `base`, its
            // entries compared above, and no title code runs yet. The alloc's detour goes
            // first: alone it commits pages that are committed already.
            let placed = entries.iter().all(|&(name, f, hook, original)| {
                match unsafe { larp_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, original) } {
                    Ok(()) => true,
                    Err(e) => {
                        tracing::warn!("hook: {name} at title+{:#x} not placed: {e}", f.rva);
                        false
                    }
                }
            });
            if placed {
                larp_hle::wcdemand::arm(base + c.wc_heap_allocator);
                tracing::debug!("hook: write-combined heap reserved, committed as the title allocates from it");
            }
        }
    }
    // SAFETY (every patch below): the table is for this exact image (its
    // hash), mapped at `base`; each patch replaces bytes it compares
    // first with as many, and no title code runs yet.
    let heap = c
        .wc_heap
        .iter()
        .filter(|&&(rva, size)| match unsafe {
            larp_loader::patch(base + rva, &size.to_le_bytes(), &WC_HEAP.to_le_bytes())
        } {
            Ok(()) => true,
            Err(e) => {
                tracing::warn!("hook: write-combined heap size at title+{rva:#x} not patched: {e}");
                false
            }
        })
        .count();
    tracing::debug!(
        "hook: write-combined heap of {WC_HEAP:#x} bytes in {heap} of {} rows of the title's sizes",
        c.wc_heap.len()
    );

    let table = match larp_loader::near_data(base + c.alias_page_table, ALIAS_PAGES as usize * 8) {
        Ok(table) => table,
        Err(e) => {
            tracing::warn!("hook: alias pool not enlarged: {e}");
            return;
        }
    };
    // An instruction that addresses the table, aimed at `to`.
    let lea = |rva: usize, head: [u8; 3], to: usize| -> Option<[u8; 7]> {
        let disp = i32::try_from(to as i64 - (base + rva + 7) as i64).ok()?;
        let mut code = [0u8; 7];
        code[..3].copy_from_slice(&head);
        code[3..].copy_from_slice(&disp.to_le_bytes());
        Some(code)
    };
    let image = base + c.alias_page_table;
    let mut moved = 0;
    for &(rva, head) in &c.alias_page_table_uses {
        let done = match (lea(rva, head, image), lea(rva, head, table)) {
            (Some(old), Some(new)) => unsafe { larp_loader::patch(base + rva, &old, &new) }.map_err(|e| e.to_string()),
            _ => Err("the table of ours is out of reach".to_owned()),
        };
        if let Err(e) = done {
            tracing::warn!("hook: alias pool not enlarged: its page table's use at title+{rva:#x}: {e}");
            break;
        }
        moved += 1;
    }
    if moved < c.alias_page_table_uses.len() {
        // All four or none: the page allocation fills the table the placer reads.
        for &(rva, head) in &c.alias_page_table_uses[..moved] {
            if let (Some(old), Some(new)) = (lea(rva, head, image), lea(rva, head, table)) {
                // SAFETY: as above; the bytes written a moment ago.
                let _ = unsafe { larp_loader::patch(base + rva, &new, &old) };
            }
        }
        return;
    }
    let pages = c
        .alias_pages
        .iter()
        .filter(|&&(rva, opcode, count)| {
            let code = |n: u32| {
                let mut code = [opcode; 5];
                code[1..].copy_from_slice(&n.to_le_bytes());
                code
            };
            match unsafe { larp_loader::patch(base + rva, &code(count), &code(ALIAS_PAGES)) } {
                Ok(()) => true,
                Err(e) => {
                    tracing::warn!("hook: alias pool page count at title+{rva:#x} not patched: {e}");
                    false
                }
            }
        })
        .count();
    if pages > 0 {
        larp_hle::alias_pool_pages(ALIAS_PAGES as usize);
    }
    tracing::debug!(
        "hook: alias pool of {ALIAS_PAGES:#x} pages ({} MiB) in {pages} of {} console models' counts, its page table moved to {table:#x}",
        ALIAS_PAGES as usize >> 4,
        c.alias_pages.len()
    );
}

/// The title's functions as they were, for the detours below, and where
/// its globals for the pager's windows are.
static RELEASE: AtomicUsize = AtomicUsize::new(0);
static RELEASE_MAP: AtomicUsize = AtomicUsize::new(0);
static VERTEX_FILLS: [AtomicUsize; 3] = [const { AtomicUsize::new(0) }; 3];
static WINDOW_GLOBALS: [AtomicUsize; 3] = [const { AtomicUsize::new(0) }; 3];

/// The pager's windows as the title's globals hold them now.
fn pager_windows() -> larp_hle::streamed::Windows {
    // SAFETY: the title's globals, eight bytes each, in its mapped image
    // (their addresses were stored before any detour could run).
    let read = |i: usize| unsafe { (WINDOW_GLOBALS[i].load(Ordering::Relaxed) as *const usize).read_volatile() };
    larp_hle::streamed::Windows { cpu: read(0), size: read(1), gpu: read(2) }
}

/// The physical chunks of a resource map as the title lays it out: counts
/// of virtual and physical chunks at +0 and +1, chunks of 24 bytes
/// `{source, destination, size}` from +16, the physical ones after the
/// virtual ones; (destination, size) of each.
///
/// # Safety
/// `map` is a resource map the title passed to one of its functions, alive
/// for the call.
unsafe fn physical_chunks(map: *const u8) -> Vec<(usize, usize)> {
    // SAFETY: by the contract, the header and the chunks it counts.
    unsafe {
        let (virtuals, physicals) = (usize::from(map.read()), usize::from(map.add(1).read()));
        (virtuals..virtuals + physicals)
            .map(|i| {
                let chunk = map.add(16 + 24 * i).cast::<u64>();
                (chunk.add(1).read_unaligned() as usize, chunk.add(2).read_unaligned() as usize)
            })
            .collect()
    }
}

/// In place of `xmem_pager_writeback_ranges_if_unaliased_q(map)`, with the
/// layer's allocator in the pager's place (`larp_gpu::pager`): the map's
/// physical chunks are final. The title's function does nothing else on a
/// console with a GPU, and with the pager's windows one it writes the
/// chunks' cache lines back, which is the console's concern and not the
/// host's. It has no result (what it leaves in the register is the window's
/// address or its loop's counter).
extern "system" fn chunks_placed(map: *const u8) {
    // SAFETY: the map the title passed, alive for this call.
    let chunks = unsafe { physical_chunks(map) };
    larp_hle::streamed::placed(pager_windows(), &chunks);
}

/// In place of `xmem_stream_free_single_chunk_q(address, size,
/// is_physical)`: a physical chunk stops being final, then the function
/// gives it back (from then on it can be handed out again).
extern "system" fn chunk_released(address: u64, size: u64, is_physical: u64) -> u64 {
    // SAFETY: as above, three arguments.
    let original: extern "system" fn(u64, u64, u64) -> u64 =
        unsafe { std::mem::transmute(RELEASE.load(Ordering::Acquire)) };
    // A byte, in the low byte of its register.
    if is_physical & 0xff != 0 {
        larp_hle::streamed::released(
            pager_windows(),
            address as usize,
            size as usize,
            larp_hle::streamed::Release::Chunk,
        );
    }
    original(address, size, is_physical)
}

/// In place of `xmem_resource_map_release_q(manager, map)`: the map's
/// physical chunks that go back other than through
/// `xmem_stream_free_single_chunk_q` (under 0x801 bytes, to the tiny slab;
/// all of a map with a page count at +2) stop being final, then the
/// function releases the map.
extern "system" fn map_released(manager: usize, map: *const u8) -> u64 {
    // SAFETY: as above, two arguments.
    let original: extern "system" fn(usize, *const u8) -> u64 =
        unsafe { std::mem::transmute(RELEASE_MAP.load(Ordering::Acquire)) };
    // SAFETY: the map the title passed, alive for this call.
    let (whole, chunks) = unsafe { (map.add(2).cast::<u16>().read_unaligned() != 0, physical_chunks(map)) };
    let windows = pager_windows();
    for (address, size) in chunks {
        if address != 0 && (whole || size < 0x801) {
            larp_hle::streamed::released(windows, address, size, larp_hle::streamed::Release::InMap);
        }
    }
    original(manager, map)
}

/// In place of one of the three functions that write the vertices of a
/// vertex-buffer editor copy (`fn(owner, ...)`): the function itself, then
/// the bytes of the vertex buffer of the copy the owner now shows are final
/// (`larp_gpu::streamed::filled`). The buffer has no resource of the API
/// (bind 9: `gbuf_wants_d3d_resource` is false), so its range is read from
/// the title's buffer object.
fn vertex_copy_filled<const N: usize>(owner: u64, b: u64, c: u64, d: u64) -> u64 {
    // SAFETY: the function as it was; it takes at most four integer
    // arguments and its `rax` is passed back as it comes.
    let original: extern "system" fn(u64, u64, u64, u64) -> u64 =
        unsafe { std::mem::transmute(VERTEX_FILLS[N].load(Ordering::Acquire)) };
    let result = original(owner, b, c, d);
    // SAFETY: the owner the title passed, alive for this call: its current
    // copy at +32 (null if none was made), the copy's vertex buffer object
    // at +32 (null if its creation failed), which the copy keeps alive.
    let (memory, len) = unsafe {
        let copy = (owner as *const u8).add(32).cast::<usize>().read_unaligned();
        let buffer = if copy == 0 { 0 } else { (copy as *const u8).add(32).cast::<usize>().read_unaligned() };
        if buffer == 0 {
            (0, 0)
        } else {
            let buffer = resource_at(buffer as *const u8);
            (buffer.memory, buffer.len)
        }
    };
    larp_hle::streamed::filled(pager_windows(), memory, len);
    result
}

extern "system" fn vertex_copy_filled_0(owner: u64, b: u64, c: u64, d: u64) -> u64 {
    vertex_copy_filled::<0>(owner, b, c, d)
}

extern "system" fn vertex_copy_filled_1(owner: u64, b: u64, c: u64, d: u64) -> u64 {
    vertex_copy_filled::<1>(owner, b, c, d)
}

extern "system" fn vertex_copy_filled_2(owner: u64, b: u64, c: u64, d: u64) -> u64 {
    vertex_copy_filled::<2>(owner, b, c, d)
}

/// Detours the streaming pager's placement and releases of chunks in the
/// image at `base`, if it is a build we have them for: what they say makes
/// physical chunks final for the host copies (`larp_gpu::streamed`).
/// Call before the title runs.
pub fn streamed_final(blake3_hex: &str, base: usize) {
    let Some(chunks) = larp_game::hooks::hooks(blake3_hex).and_then(|h| h.streamed) else {
        tracing::warn!("hook: none for this build (streamed chunks): no streamed chunk is final");
        return;
    };
    for (slot, rva) in WINDOW_GLOBALS.iter().zip([chunks.window_a, chunks.window_size, chunks.window_b]) {
        slot.store(base + rva, Ordering::Relaxed);
    }
    // The vertex copies' fills: without them a vertex copy's piece keeps
    // the bytes it had when it was made (`larp_gpu::pieces::filled`).
    let fills = [
        ("gbuf_vertex_copy_fill_q", vertex_copy_filled_0 as *const () as usize),
        ("gbuf_vertex_copy_fill_from_editor_q", vertex_copy_filled_1 as *const () as usize),
        ("gbuf_vertex_copy_fill_b_q", vertex_copy_filled_2 as *const () as usize),
    ];
    for (((name, hook), f), original) in fills.into_iter().zip(&chunks.vertex_copy_fills).zip(&VERTEX_FILLS) {
        // SAFETY: the table is for this exact image (its hash), mapped at
        // `base`, and no title code runs yet.
        match unsafe { larp_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, original) } {
            Ok(()) => tracing::debug!("hook: {name} at title+{:#x} (streamed chunks)", f.rva),
            Err(e) => tracing::warn!(
                "hook: {name} at title+{:#x} not placed: {e}; vertex copies it fills keep the bytes \
                 they were made with (streamed chunks)",
                f.rva
            ),
        }
    }
    // The releases first: a placement detoured without them would leave
    // ranges final after their release.
    let detours = [
        ("xmem_stream_free_single_chunk_q", &chunks.release, chunk_released as *const () as usize, &RELEASE),
        ("xmem_resource_map_release_q", &chunks.release_map, map_released as *const () as usize, &RELEASE_MAP),
    ];
    for (name, f, hook, original) in detours {
        // SAFETY: the table is for this exact image (its hash), mapped at
        // `base`, and no title code runs yet.
        match unsafe { larp_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, original) } {
            Ok(()) => tracing::debug!("hook: {name} at title+{:#x} (streamed chunks)", f.rva),
            Err(e) => {
                tracing::warn!(
                    "hook: {name} at title+{:#x} not placed: {e}; no streamed chunk is final \
                     (streamed chunks)",
                    f.rva
                );
                return;
            }
        }
    }
    let f = &chunks.place;
    // SAFETY: as above; the function is replaced for good (its entry is
    // compared first).
    match unsafe { larp_loader::replace(base + f.rva, f.entry, chunks_placed as *const () as usize) } {
        Ok(()) => tracing::debug!(
            "hook: xmem_pager_writeback_ranges_if_unaliased_q at title+{:#x} replaced (streamed chunks)",
            f.rva
        ),
        Err(e) => {
            tracing::warn!(
                "hook: xmem_pager_writeback_ranges_if_unaliased_q at title+{:#x} not replaced: {e}; no \
                 streamed chunk is final (streamed chunks)",
                f.rva
            );
            return;
        }
    }
}

/// Where the title keeps what the replacements of its pager read: the
/// windows' bases and size, the prereserved window and its size (offsets
/// resolved to addresses), and the functions the readback's destination
/// calls.
static PAGER_GLOBALS: std::sync::OnceLock<PagerGlobals> = std::sync::OnceLock::new();
static MIP_JOB_ALLOC_ORIG: AtomicUsize = AtomicUsize::new(0);

/// Detour around `0x20CF700(free_bytes)` when `LARP_STREAM_POOL_12G=1`: clamps
/// free bytes so `[job + 0x24]` never exceeds `0x7FFF` 64 KiB pages and
/// `0x43C513D` (`shl eax, 0x10; movsxd rcx, eax`) can never overflow `i32`.
extern "system" fn mip_job_alloc_clamped(free_bytes: u64) -> usize {
    let clamped = larp_hle::pager::clamp_mip_job_free_bytes(free_bytes as i64);
    // SAFETY: trampoline installed by `larp_loader::detour` before the title runs.
    let orig: extern "system" fn(u64) -> usize = unsafe { std::mem::transmute(MIP_JOB_ALLOC_ORIG.load(Ordering::Acquire)) };
    orig(clamped)
}

struct PagerGlobals {
    window_a: usize,
    window_size: usize,
    window_b: usize,
    prereserved: usize,
    prereserved_size: usize,
    readback: larp_game::hooks::ReadbackCalls,
    base: usize,
}

fn pager_globals() -> &'static PagerGlobals {
    PAGER_GLOBALS.get().expect("set before the replacements are placed")
}

/// In place of `xmem_pager_init(window_size, pool_size)`: the arena of the
/// layer's allocator, of the window's size (the prereserved window's, which
/// overrides the argument as in the title's code), in the title's window's
/// address range (XMem flags 0x21: from 4 GiB to 2^40), published as both
/// windows; no pool, no pool view, no queue. Beside it, by the same call,
/// the range of the pieces' addresses (`larp_gpu::pieces`), of the
/// same size: reserved, never backed. 0 if the windows are set already, or
/// the arena cannot be reserved (said).
extern "system" fn pager_init(window_size: u64, _pool_size: u64) -> u64 {
    let g = pager_globals();
    // SAFETY: the title's globals, eight bytes each, in its mapped image.
    let read = |at: usize| unsafe { (at as *const u64).read_volatile() };
    if read(g.window_a) != 0 {
        return 0;
    }
    let (pre, pre_size) = (read(g.prereserved), read(g.prereserved_size));
    let size = if pre != 0 && pre_size != 0 { pre_size } else { window_size } as usize;
    const MEM_RESERVE: u32 = 0x2000;
    const PAGE_READWRITE: u32 = 4;
    let arena =
        larp_hle::modules::xmem::XMemVirtualAlloc(std::ptr::null_mut(), size, MEM_RESERVE, 0x21, PAGE_READWRITE);
    if arena.is_null() {
        larp_hle::pager::not_reserved(size);
        return 0;
    }
    larp_hle::pager::open(arena as usize, size);
    let pieces =
        larp_hle::modules::xmem::XMemVirtualAlloc(std::ptr::null_mut(), size, MEM_RESERVE, 0x21, PAGE_READWRITE);
    if pieces.is_null() {
        larp_hle::pieces::not_reserved(size);
    } else {
        larp_hle::pieces::open(pieces as usize, size);
    }
    // SAFETY: the title's globals, as above; no title thread reads them
    // before the init returns.
    unsafe {
        (g.window_size as *mut u64).write_volatile(size as u64);
        (g.window_b as *mut u64).write_volatile(arena as u64);
        (g.window_a as *mut u64).write_volatile(arena as u64);
    }
    1
}

/// In place of `xmem_pager_alloc_resource_map(cmds, map)`.
extern "system" fn pager_alloc_map(_cmds: usize, map: *mut u8) -> u64 {
    // SAFETY: the title's resource map, alive for the call.
    u64::from(unsafe { larp_hle::pager::alloc_map(map) })
}

/// In place of `xmem_pager_free_resource_map(cmds, map)`.
extern "system" fn pager_free_map(_cmds: usize, map: *mut u8) {
    // SAFETY: as above.
    unsafe { larp_hle::pager::free_map(map) }
}

/// In place of `xmem_pager_span_encode(address, size)`: no span of pool
/// pages, so every read names its destination by address.
extern "system" fn pager_span_encode(_address: u64, _size: u64) -> u64 {
    0
}

/// In place of `xmem_readback_item_alloc_dest_q(item)` (0x1409799E0, read
/// in its disassembly): it sizes the item and says where the CPU reads the
/// texture, as the title's does with three differences. The copy into a
/// block of the general heap is made whenever `tex_readback_copy_wanted_q`
/// says so (the title's test that window A is not window B is gone: the
/// card's memory is apart from the processor's here, always); the
/// texture's address is taken as it is (the title moves one in window B
/// into window A; the allocator's arena is both windows); and an item over
/// a texture the card writes reads a block of the layer's (below).
///
/// The item (`title_tex_readback_item`): +8 its descriptor (width +8, height
/// +0xA, depth +0xC, dimension +0xE, format +0xF), +0x18 the CPU's source,
/// +0x24 the size, +0x30 the texture, +0x38 the getter, +0x40 the mip
/// (eight bytes copied), +0x48 the kind, +0x50 the copy's destination,
/// +0x58 the row pitch. The texture (`title_gpu_resource`): +8 the count,
/// +0xC the stride (low 12 bits), +0xE the bind flags, +0x10 the memory
/// flags, +0x18 the memory, +0x20 the resource, +0x30 the attribute list,
/// +0x38 its descriptor, whose byte +0xC (+0x44) holds the flags.
extern "system" fn readback_dest(item: *mut u8) -> u64 {
    let g = pager_globals();
    let calls = &g.readback;
    let at = |rva: usize| g.base + rva;
    // SAFETY: the title's functions at their offsets in this build, with
    // the signatures read in their disassembly.
    let (substitute, blocks, bits, getter, set_getter, copy_wanted, new16, plain_size) = unsafe {
        (
            std::mem::transmute::<usize, extern "system" fn(u32) -> u32>(at(calls.substitute)),
            std::mem::transmute::<usize, extern "system" fn(u32, u32, u32) -> u32>(at(calls.blocks)),
            std::mem::transmute::<usize, extern "system" fn(u32) -> u32>(at(calls.bits)),
            std::mem::transmute::<usize, extern "system" fn(*mut u8) -> usize>(at(calls.getter)),
            std::mem::transmute::<usize, extern "system" fn(*mut u8, usize)>(at(calls.set_getter)),
            std::mem::transmute::<usize, extern "system" fn(usize, u8) -> u64>(at(calls.copy_wanted)),
            std::mem::transmute::<usize, extern "system" fn(u64) -> u64>(at(calls.new16)),
            std::mem::transmute::<usize, extern "system" fn(*mut u8) -> u32>(at(calls.plain_size)),
        )
    };
    // SAFETY: the item the title passed and its texture, alive for the call,
    // at the offsets above.
    unsafe {
        let mut format = u32::from(item.add(0xF).read());
        if (format <= 0x37 && (0x0080_0100_0010_0000u64 >> format) & 1 != 0) || format == 0x76 {
            format = substitute(format);
            item.add(0xF).write(format as u8);
        }
        let texture = item.add(0x30).cast::<*mut u8>().read_unaligned();
        // Block-compressed formats (BC1 to BC5, BC6H and BC7, and 121 to 124):
        // a row of blocks is four rows of pixels.
        let bc = (format.wrapping_sub(0x46) as u8) < 0xF
            || (format.wrapping_sub(0x5E) as u8) < 6
            || (format.wrapping_sub(0x79) as u8) < 4;
        let shift = u32::from(bc) * 2;
        let width = blocks(u32::from(item.add(8).cast::<u16>().read_unaligned()), format, 0);
        let height = blocks(u32::from(item.add(0xA).cast::<u16>().read_unaligned()), format, 0);
        // Bits times width, in bytes (per row of blocks for a compressed
        // format), on 256 bytes, at least 256.
        let row = (bits(format).wrapping_mul(width) >> ((shift ^ 3) & 31)).wrapping_add(0xFF) & 0xFFFF_FF00;
        let pitch = if row >= 0x101 { row } else { 0x100 };
        item.add(0x58).cast::<u32>().write_unaligned(pitch);
        let depth =
            if item.add(0xE).read() == 3 { u32::from(item.add(0xC).cast::<u16>().read_unaligned()) } else { 1 };
        item.add(0x24).cast::<u32>().write_unaligned(depth.wrapping_mul(height).wrapping_mul(pitch >> shift));
        item.add(0x50).cast::<u64>().write_unaligned(0);
        // A texture the card writes: the console's reader read its memory
        // in place, through a layout of the texture's. Here the item reads
        // a block of the layer's holding the item's level, rows in order at
        // the item's pitch (`crate::copyback::item_block`), through the
        // layout of the item's description (its level the first) in the
        // plain layout: swizzle mode (byte 8) 0 and flags byte 0xC without
        // 0x10, which would force a tiled mode (`tex_desc_to_d3d_desc`).
        let resource = texture.add(0x20).cast::<usize>().read_unaligned();
        if crate::copyback::card_written(resource) {
            let mut block = [0u64; 4];
            let b = block.as_mut_ptr().cast::<u8>();
            std::ptr::copy_nonoverlapping(item.add(8).cast_const(), b, 14);
            b.add(8).write(0);
            b.add(0xC).write(b.add(0xC).read() & !0x10);
            b.add(0xE).write(texture.add(0x10).read() & 3);
            b.add(0x18).cast::<u32>().write_unaligned(u32::from(texture.add(0xE).cast::<u16>().read_unaligned()));
            b.add(0x1C).write(item.add(0x48).read());
            let layout = getter(b);
            set_getter(item, layout);
            return crate::copyback::item_block(item as usize, resource, layout);
        }
        // The getter's block: the texture's descriptor (its first 14
        // bytes), the memory flags' low two bits, the item's mip (eight
        // bytes), the bind flags, the kind. The title leaves byte 15 and
        // the last three as its stack held them; here they are 0.
        let mut block = [0u64; 4];
        let b = block.as_mut_ptr().cast::<u8>();
        b.cast::<u64>().write_unaligned(texture.add(0x38).cast::<u64>().read_unaligned());
        b.add(6).cast::<u64>().write_unaligned(texture.add(0x3E).cast::<u64>().read_unaligned());
        b.add(0xE).write(texture.add(0x10).read() & 3);
        b.add(0x10).cast::<u64>().write_unaligned(item.add(0x40).cast::<u64>().read_unaligned());
        b.add(0x18).cast::<u32>().write_unaligned(u32::from(texture.add(0xE).cast::<u16>().read_unaligned()));
        b.add(0x1C).write(item.add(0x48).read());
        set_getter(item, getter(b));
        let mut memory = texture.add(0x18).cast::<u64>().read_unaligned();
        if memory == 0 {
            // The resource's GPU address (its vtable's +88).
            let resource = texture.add(0x20).cast::<*mut usize>().read_unaligned();
            let vtable = resource.read() as *const usize;
            let gpu_address: extern "system" fn(*mut usize) -> u64 = std::mem::transmute(vtable.add(11).read());
            memory = gpu_address(resource);
        }
        let bytes = u32::from(texture.add(0xC).cast::<u16>().read_unaligned() & 0xFFF)
            .wrapping_mul(texture.add(8).cast::<u32>().read_unaligned());
        if copy_wanted(texture.add(0x30).cast::<usize>().read_unaligned(), texture.add(0x44).read()) != 0 {
            memory = new16(u64::from(bytes));
            item.add(0x50).cast::<u64>().write_unaligned(memory);
        }
        item.add(0x18).cast::<u64>().write_unaligned(memory);
        let size = if bytes != 0 { bytes } else { plain_size(item.add(8)) };
        item.add(0x24).cast::<u32>().write_unaligned(size);
        u64::from(size)
    }
}

/// Replaces the streaming pager's entry points in the image at `base` with
/// the layer's allocator (`larp_gpu::pager`). All or none: every entry
/// is compared before the first is written. The layer serves streamed
/// memory only through the allocator, so a build with no table, or an
/// image whose entries are not the code the table names, is an error that
/// stops the run. Call before the title runs, and before
/// [`streamed_final`], which follows it.
/// `budget`: the pool budget the launch asked for in the title's place, in
/// bytes (`larp_gpu::pager`, `lower_budget`).
pub fn stream_pager(blake3_hex: &str, base: usize, budget: Option<u64>) -> Result<(), String> {
    let Some(p) = larp_game::hooks::hooks(blake3_hex).and_then(|h| h.stream_pager) else {
        return Err("no table of the streaming pager's entry points for this build (stream pager): the layer serves \
                    streamed memory only through its allocator in the pager's place"
            .into());
    };
    let replacements = [
        ("xmem_pager_init", p.init, pager_init as *const () as usize),
        ("xmem_pager_alloc_resource_map", p.alloc_map, pager_alloc_map as *const () as usize),
        ("xmem_pager_free_resource_map", p.free_map, pager_free_map as *const () as usize),
        ("xmem_pager_span_encode", p.span_encode, pager_span_encode as *const () as usize),
        ("xmem_readback_item_alloc_dest_q", p.readback_dest, readback_dest as *const () as usize),
    ];
    // SAFETY: the image is mapped at `base`; each entry's bytes are read.
    let differs = replacements
        .iter()
        .find(|(_, f, _)| unsafe { std::slice::from_raw_parts((base + f.rva) as *const u8, f.entry.len()) } != f.entry);
    if let Some((name, f, _)) = differs {
        return Err(format!(
            "{name} at title+{:#x} is not the code the table names (stream pager): the layer serves streamed memory \
             only through its allocator in the pager's place",
            f.rva
        ));
    }
    let _ = PAGER_GLOBALS.set(PagerGlobals {
        window_a: base + p.window_a,
        window_size: base + p.window_size,
        window_b: base + p.window_b,
        prereserved: base + p.prereserved,
        prereserved_size: base + p.prereserved_size,
        readback: p.readback_calls,
        base,
    });
    larp_hle::pager::install(
        larp_hle::pager::Title {
            lock: base + p.lock,
            lock_fn: base + p.lock_fn,
            unlock_fn: base + p.unlock_fn,
            used: base + p.used,
            budget: base + p.budget,
            starved: base + p.starved,
            peak: base + p.peak,
            categories: base + p.categories,
        },
        larp_hle::modules::dstorage::destination_in_flight,
        budget,
    );
    for (name, f, hook) in replacements {
        // SAFETY: the table is for this exact image (its hash), mapped at
        // `base`, its entries compared above, and no title code runs yet.
        match unsafe { larp_loader::replace(base + f.rva, f.entry, hook) } {
            Ok(()) => tracing::debug!("hook: {name} at title+{:#x} replaced (stream pager)", f.rva),
            // With some replaced and not all, hand-outs and releases would
            // go to two allocators.
            Err(e) => panic!("{name} at title+{:#x} not replaced after its entry was compared: {e}; the pager would be \
                              half replaced", f.rva),
        }
    }
    if larp_hle::pager::stream_pool_12g_enabled() {
        let f = p.mip_job_alloc;
        // SAFETY: image is mapped at `base`; entry bytes verified against scarlett.exe.
        let matches = unsafe { std::slice::from_raw_parts((base + f.rva) as *const u8, f.entry.len()) } == f.entry;
        if !matches {
            tracing::error!(
                rva = format_args!("{:#x}", f.rva),
                "hook: 0x20CF700 entry bytes mismatch; refusing LARP_STREAM_POOL_12G unlock"
            );
            larp_hle::pager::set_mip_job_clamp_installed(false);
        } else {
            // SAFETY: exact image hash and entry bytes verified above, no title code runs yet.
            match unsafe {
                larp_loader::detour(
                    base + f.rva,
                    f.entry,
                    f.rip_relative,
                    mip_job_alloc_clamped as *const () as usize,
                    &MIP_JOB_ALLOC_ORIG,
                )
            } {
                Ok(()) => {
                    larp_hle::pager::set_mip_job_clamp_installed(true);
                    tracing::info!(
                        "hook: mip_job_alloc at title+{:#x} detoured with mandatory 0x7FFF free-page clamp (LARP_STREAM_POOL_12G=1)",
                        f.rva
                    );
                }
                Err(e) => {
                    tracing::error!(
                        "hook: mip_job_alloc at title+{:#x} detour failed ({e}); refusing LARP_STREAM_POOL_12G unlock",
                        f.rva
                    );
                    larp_hle::pager::set_mip_job_clamp_installed(false);
                }
            }
        }
    }
    Ok(())
}

/// The title's function that calls a render phase, as it was; the offset
/// of the phase's number in its record; and for each number the names of
/// its zone on the card's rows and of its zone on the recording thread.
static PHASE_INVOKE: AtomicUsize = AtomicUsize::new(0);
static PHASE_ID: AtomicUsize = AtomicUsize::new(0);
static PHASE_NAMES: std::sync::OnceLock<Vec<(&'static str, &'static str)>> = std::sync::OnceLock::new();

/// In place of the title's call of a render phase: the same call, with the
/// phase named to the layer for as long as it records
/// (`larp_hle::cardzones::title_records`), and a zone on this thread.
extern "system" fn phase_invoke(phase: usize) -> u64 {
    // SAFETY: the address the detour stored, of the function's moved start.
    let original: extern "system" fn(usize) -> u64 = unsafe { std::mem::transmute(PHASE_INVOKE.load(Ordering::Acquire)) };
    // SAFETY: the title's record of the phase, which it is about to read.
    let id = unsafe { ((phase + PHASE_ID.load(Ordering::Relaxed)) as *const u32).read_unaligned() };
    let names = PHASE_NAMES.get().and_then(|names| names.get(id as usize)).copied();
    let _zone = larp_tracy::Zone::named(names.map_or("title records a phase", |n| n.1));
    let before = larp_hle::cardzones::title_records_phase(Some(id), names.map(|n| n.0));
    let result = original(phase);
    larp_hle::cardzones::title_records_phase(before.0, before.1);
    result
}

/// In a build that is a profiler's client (or when `LARP_TIME_PHASES=1`):
/// detours the title's call of a render phase in the image at `base`, if it
/// is a build we have it for, so the zones of the card's time are grouped by
/// the phase whose work they are. Call before the title runs.
pub fn render_phases(blake3_hex: &str, base: usize) {
    let time_top_on = std::env::var("LARP_TIME_TOP")
        .ok()
        .is_some_and(|v| v.trim().parse::<usize>().ok().is_some_and(|n| n > 0));
    if !larp_tracy::ON
        && !larp_core::opts::env_on("LARP_TIME_PHASES")
        && !larp_core::opts::env_on("LARP_BARRIER_STATS")
        && !time_top_on
    {
        return;
    }
    const WITHOUT: &str = "the zones of the card's time are not grouped by the title's phases";
    let Some(phases) = larp_game::hooks::hooks(blake3_hex).and_then(|h| h.render_phases) else {
        tracing::warn!("hook: none for this build (render phases): {WITHOUT}");
        return;
    };
    PHASE_ID.store(phases.id, Ordering::Relaxed);
    let _ = PHASE_NAMES.set(
        (0..256u32)
            .map(|id| -> (&'static str, &'static str) {
                let text = match phases.names.iter().find(|(n, _)| *n == id) {
                    Some((_, name)) => format!("phase {id}: {name}"),
                    None => format!("phase {id}"),
                };
                let recorded = format!("title records {text}");
                (Box::leak(text.into_boxed_str()), Box::leak(recorded.into_boxed_str()))
            })
            .collect(),
    );
    let f = phases.invoke;
    // SAFETY: the table is for this exact image (its hash), mapped at
    // `base`, and no title code runs yet.
    match unsafe { larp_loader::detour(base + f.rva, f.entry, f.rip_relative, phase_invoke as *const () as usize, &PHASE_INVOKE) } {
        Ok(()) => tracing::debug!("hook: frame_render_phase_invoke at title+{:#x} (render phases)", f.rva),
        Err(e) => tracing::warn!("hook: frame_render_phase_invoke at title+{:#x} not placed: {e}; {WITHOUT} (render phases)", f.rva),
    }
}

/// `frame_render_phases_create` as it was.
static PHASES_CREATE: AtomicUsize = AtomicUsize::new(0);

/// In place of `frame_render_phases_create()`: the function, which ends
/// with the title's own wait for all its pipeline jobs, then the layer's
/// wait for the host pipelines of what it created
/// (`larp_gpu::pipeline`, `make::wait_until_all_made`).
extern "system" fn phases_created() -> u64 {
    // SAFETY: the function as it was; it takes no argument.
    let original: extern "system" fn() -> u64 = unsafe { std::mem::transmute(PHASES_CREATE.load(Ordering::Acquire)) };
    let result = original();
    larp_hle::modules::d3d12x::wait_until_all_made();
    result
}

/// Detours the routine that builds the title's render phases in the image
/// at `base`, if it is a build we have it for: the title then waits there
/// for the host pipelines too, and its world does not start before they
/// are made. Call before the title runs.
pub fn render_phases_create(blake3_hex: &str, base: usize) {
    const WITHOUT: &str = "a first run's world starts while its pipelines are still being made";
    let Some(f) = larp_game::hooks::hooks(blake3_hex).and_then(|h| h.render_phases_create) else {
        tracing::warn!("hook: none for this build (frame_render_phases_create): {WITHOUT}");
        return;
    };
    // SAFETY: the table is for this exact image (its hash), mapped at
    // `base`, and no title code runs yet.
    match unsafe { larp_loader::detour(base + f.rva, f.entry, f.rip_relative, phases_created as *const () as usize, &PHASES_CREATE) } {
        Ok(()) => tracing::debug!("hook: frame_render_phases_create at title+{:#x} (held until every pipeline is made)", f.rva),
        Err(e) => tracing::warn!("hook: frame_render_phases_create at title+{:#x} not placed: {e}; {WITHOUT}", f.rva),
    }
}

/// `frame_game_state_ingame_tick_q` as it was.
static INGAME_TICK: AtomicUsize = AtomicUsize::new(0);

/// In place of `frame_game_state_ingame_tick_q(state)`: the function,
/// between the driver's sleep with the start of a frame's simulation and
/// that simulation's end (`larp_gpu::reflex`).
extern "system" fn ingame_ticking(state: usize) -> usize {
    // SAFETY: the function as it was; its caller passes the state alone.
    let original: extern "system" fn(usize) -> usize = unsafe { std::mem::transmute(INGAME_TICK.load(Ordering::Acquire)) };
    larp_hle::reflex::tick_begin();
    let result = original(state);
    larp_hle::reflex::tick_end();
    result
}

/// `frame_post_frame_token` as it was.
static POST_FRAME_TOKEN: AtomicUsize = AtomicUsize::new(0);

/// In place of `frame_post_frame_token(token)`, which the render thread
/// calls as it begins a frame: the frame takes its number
/// (`larp_gpu::reflex`), a change of upscaler not yet taken asks for the
/// title's frame reset (`larp_gpu::dlss` `render_frame_begins`), then
/// the function, which posts the item the submit thread runs.
extern "system" fn frame_token_posting(token: u64) -> u64 {
    // SAFETY: the function as it was.
    let original: extern "system" fn(u64) -> u64 = unsafe { std::mem::transmute(POST_FRAME_TOKEN.load(Ordering::Acquire)) };
    larp_hle::modules::placement::sync_subrender_priorities();
    larp_hle::reflex::frame_posted(token);
    larp_hle::dlss::render_frame_begins();
    crate::hud_virtual::frame_begins();
    original(token)
}

/// Detours the title's in-game tick and its render thread's posting of a
/// frame's token item in the image at `base`, if it is a build we have them
/// for: the driver's low latency mode then decides when a frame's
/// simulation starts, the frame's number goes with it to its present, and
/// the render thread's frame begin is where the upscaler asks for a frame reset
/// (the third place, the frame heaps' flip, is a heap event's hook). Call
/// before the title runs.
pub fn reflex(blake3_hex: &str, base: usize) {
    let hooks = larp_game::hooks::hooks(blake3_hex);
    const NO_TICK: &str = "Reflex's markers have no simulation and its sleep is not called";
    const NO_POST: &str = "no present carries its tick's frame number, and a change of upscaler waits for the next start";
    let places = [
        ("frame_game_state_ingame_tick_q", hooks.and_then(|h| h.ingame_tick), ingame_ticking as *const () as usize, &INGAME_TICK, NO_TICK),
        ("frame_post_frame_token", hooks.and_then(|h| h.post_frame_token), frame_token_posting as *const () as usize, &POST_FRAME_TOKEN, NO_POST),
    ];
    for (name, function, replacement, original, without) in places {
        let Some(f) = function else {
            tracing::warn!("hook: none for this build ({name}): {without}");
            continue;
        };
        // SAFETY: the table is for this exact image (its hash), mapped at
        // `base`, and no title code runs yet.
        match unsafe { larp_loader::detour(base + f.rva, f.entry, f.rip_relative, replacement, original) } {
            Ok(()) => {
                tracing::debug!("hook: {name} at title+{:#x} (Reflex)", f.rva);
                if std::ptr::eq(original, &POST_FRAME_TOKEN) {
                    larp_hle::dlss::render_thread_hooked();
                }
            }
            Err(e) => tracing::warn!("hook: {name} at title+{:#x} not placed: {e}; {without}", f.rva),
        }
    }
}

/// The two functions that bind a global block's shared table, as they
/// were; where the title's byte per block is and how many blocks there are;
/// the lock one thread holds while a block's table is rewritten; first
/// binds that took the lock, and those of them that found another thread
/// holding it.
static GLOBAL_TABLE_BINDS: [AtomicUsize; 2] = [const { AtomicUsize::new(0) }; 2];
static GLOBAL_TABLE_WRITTEN: [AtomicUsize; 2] = [const { AtomicUsize::new(0) }; 2];
static GLOBAL_TABLE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
static GLOBAL_TABLE_COUNTS: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

const GLOBAL_TABLE_SHARD_COUNT: usize = 64;

#[repr(align(128))]
struct AlignedGlobalLock(std::sync::Mutex<()>);

static GLOBAL_TABLE_SHARDS: [AlignedGlobalLock; GLOBAL_TABLE_SHARD_COUNT] =
    [const { AlignedGlobalLock(std::sync::Mutex::new(())) }; GLOBAL_TABLE_SHARD_COUNT];

thread_local! {
    /// This thread is inside a bind that holds the unsharded lock (a block's
    /// setter may bind another block).
    static GLOBAL_TABLE_INSIDE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Bitmask of `GLOBAL_TABLE_SHARDS` currently held by this thread (`W5-LOCK-SHARD=1`).
    static HELD_GLOBAL_SHARDS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

struct ShardMaskGuard {
    bit: u64,
}

impl Drop for ShardMaskGuard {
    fn drop(&mut self) {
        let _ = HELD_GLOBAL_SHARDS.try_with(|m| m.set(m.get() & !self.bit));
    }
}

struct InsideGuard {
    entered: bool,
}

impl Drop for InsideGuard {
    fn drop(&mut self) {
        if self.entered {
            GLOBAL_TABLE_INSIDE.set(false);
        }
    }
}

#[inline]
fn global_block_written(index: usize) -> bool {
    let ok = index < GLOBAL_TABLE_WRITTEN[1].load(Ordering::Relaxed)
        // SAFETY: the title's array of a byte per block, in its image.
        && unsafe { ((GLOBAL_TABLE_WRITTEN[0].load(Ordering::Relaxed) + index) as *const u8).read_volatile() } & 1 != 0;
    if ok {
        std::sync::atomic::fence(Ordering::Acquire);
    }
    ok
}

fn acquire_global_shard(
    shard: usize,
    index: usize,
    held_mask: u64,
    bit: u64,
    count_contention: bool,
) -> Option<std::sync::MutexGuard<'static, ()>> {
    let lock = &GLOBAL_TABLE_SHARDS[shard].0;
    match lock.try_lock() {
        Ok(held) => Some(held),
        Err(std::sync::TryLockError::Poisoned(e)) => Some(e.into_inner()),
        Err(std::sync::TryLockError::WouldBlock) => {
            if count_contention {
                let waited = GLOBAL_TABLE_COUNTS[1].fetch_add(1, Ordering::Relaxed) + 1;
                if waited.is_power_of_two() {
                    tracing::debug!(
                        "global tables: a frame's first bind found another thread in block {index} {waited} times so far, of {} \
                         first binds",
                        GLOBAL_TABLE_COUNTS[0].load(Ordering::Relaxed) + 1
                    );
                }
            }
            if held_mask != 0 && bit < held_mask {
                loop {
                    if global_block_written(index) {
                        return None;
                    }
                    match lock.try_lock() {
                        Ok(g) => return Some(g),
                        Err(std::sync::TryLockError::Poisoned(e)) => return Some(e.into_inner()),
                        Err(std::sync::TryLockError::WouldBlock) => std::hint::spin_loop(),
                    }
                }
            } else {
                Some(lock.lock().unwrap_or_else(|e| e.into_inner()))
            }
        }
    }
}

/// In place of `desc_global_table_bind_gfx_q(context, block)` and
/// `desc_global_table_bind_compute_q(context, block)`: the function, with
/// one thread at a time in it while the block's byte says its table is not
/// written this frame. When `W5-LOCK-SHARD` is off, runs the exact unsharded
/// global lock path; when on, locks only `GLOBAL_TABLE_SHARDS[index & 63]`.
fn global_table_bound<const N: usize>(context: u64, block: u64) -> u64 {
    // SAFETY: the function as it was, two integer arguments.
    let original: extern "system" fn(u64, u64) -> u64 =
        unsafe { std::mem::transmute(GLOBAL_TABLE_BINDS[N].load(Ordering::Acquire)) };
    let index = block as u32 as usize;
    global_table_bound_with_mode(larp_core::opts::lock_shard_enabled(), index, context, block, original)
}

fn global_table_bound_unsharded(
    index: usize,
    context: u64,
    block: u64,
    original: extern "system" fn(u64, u64) -> u64,
) -> u64 {
    let written = index < GLOBAL_TABLE_WRITTEN[1].load(Ordering::Relaxed)
        // SAFETY: the title's array of a byte per block, in its image.
        && unsafe { ((GLOBAL_TABLE_WRITTEN[0].load(Ordering::Relaxed) + index) as *const u8).read_volatile() } & 1 != 0;
    if written || GLOBAL_TABLE_INSIDE.get() {
        return original(context, block);
    }
    let held = match GLOBAL_TABLE_LOCK.try_lock() {
        Ok(held) => held,
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => {
            let waited = GLOBAL_TABLE_COUNTS[1].fetch_add(1, Ordering::Relaxed) + 1;
            if waited.is_power_of_two() {
                tracing::debug!(
                    "global tables: a frame's first bind found another thread in one {waited} times so far, of {} \
                     first binds",
                    GLOBAL_TABLE_COUNTS[0].load(Ordering::Relaxed) + 1
                );
            }
            GLOBAL_TABLE_LOCK.lock().unwrap_or_else(|e| e.into_inner())
        }
    };
    GLOBAL_TABLE_COUNTS[0].fetch_add(1, Ordering::Relaxed);
    let _inside_guard = InsideGuard { entered: true };
    GLOBAL_TABLE_INSIDE.set(true);
    let result = original(context, block);
    drop(_inside_guard);
    drop(held);
    result
}

fn global_table_bound_sharded(
    index: usize,
    context: u64,
    block: u64,
    original: extern "system" fn(u64, u64) -> u64,
) -> u64 {
    if global_block_written(index) {
        return original(context, block);
    }
    let shard = index & (GLOBAL_TABLE_SHARD_COUNT - 1);
    let bit = 1u64 << shard;
    let held_mask = HELD_GLOBAL_SHARDS.try_with(|m| m.get()).unwrap_or(0);
    if held_mask & bit != 0 {
        return original(context, block);
    }

    let Some(held_shard) = acquire_global_shard(shard, index, held_mask, bit, true) else {
        return original(context, block);
    };

    if global_block_written(index) {
        drop(held_shard);
        return original(context, block);
    }

    GLOBAL_TABLE_COUNTS[0].fetch_add(1, Ordering::Relaxed);
    larp_core::engage::add(larp_core::engage::Engage::LockShardGlobalBinds);
    let _ = HELD_GLOBAL_SHARDS.try_with(|m| m.set(m.get() | bit));
    let _mask_guard = ShardMaskGuard { bit };
    let result = original(context, block);
    std::sync::atomic::fence(Ordering::Release);
    drop(_mask_guard);
    drop(held_shard);
    result
}

fn global_table_bound_with_mode(
    use_sharded: bool,
    index: usize,
    context: u64,
    block: u64,
    original: extern "system" fn(u64, u64) -> u64,
) -> u64 {
    if use_sharded {
        global_table_bound_sharded(index, context, block, original)
    } else {
        global_table_bound_unsharded(index, context, block, original)
    }
}

extern "system" fn global_table_bound_gfx(context: u64, block: u64) -> u64 {
    global_table_bound::<0>(context, block)
}

extern "system" fn global_table_bound_compute(context: u64, block: u64) -> u64 {
    global_table_bound::<1>(context, block)
}

/// Detours the two functions that bind a global block's shared table in
/// the image at `base`, if it is a build we have them for, so that one
/// thread rewrites a block's table in a frame and no other thread records
/// from it meanwhile. Call before the title runs.
pub fn global_tables(blake3_hex: &str, base: usize) {
    const WITHOUT: &str = "threads that record may rewrite a shared table of views while another reads it";
    let Some(tables) = larp_game::hooks::hooks(blake3_hex).and_then(|h| h.global_tables) else {
        tracing::warn!("hook: none for this build (global tables): {WITHOUT}");
        return;
    };
    GLOBAL_TABLE_WRITTEN[0].store(base + tables.written, Ordering::Relaxed);
    GLOBAL_TABLE_WRITTEN[1].store(tables.blocks, Ordering::Relaxed);
    let binds = [
        ("desc_global_table_bind_gfx_q", global_table_bound_gfx as *const () as usize),
        ("desc_global_table_bind_compute_q", global_table_bound_compute as *const () as usize),
    ];
    for (((name, hook), f), original) in binds.into_iter().zip(&tables.binds).zip(&GLOBAL_TABLE_BINDS) {
        // SAFETY: the table is for this exact image (its hash), mapped at
        // `base`, and no title code runs yet.
        match unsafe { larp_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, original) } {
            Ok(()) => tracing::debug!("hook: {name} at title+{:#x} (global tables)", f.rva),
            Err(e) => tracing::warn!("hook: {name} at title+{:#x} not placed: {e}; {WITHOUT} (global tables)", f.rva),
        }
    }
}

/// The two fill functions as they were (graphics, async compute).
static TABLE_FILLS: [AtomicUsize; 2] = [const { AtomicUsize::new(0) }; 2];

/// In place of a descriptor table fill `fn(binding block, layout, table)`:
/// the function fills the table, then the layer is told the table and its
/// layout, for the bind that follows on this thread
/// (`larp_gpu::tablefill`).
fn table_filled<const N: usize>(block: u64, layout: u64, table: u64) -> u64 {
    // SAFETY: the function as it was, three integer arguments; it returns
    // nothing, and `rax` is passed back as it comes.
    let original: extern "system" fn(u64, u64, u64) -> u64 =
        unsafe { std::mem::transmute(TABLE_FILLS[N].load(Ordering::Acquire)) };
    let result = original(block, layout, table);
    larp_hle::tablefill::filled(table, layout);
    result
}

extern "system" fn table_filled_gfx(block: u64, layout: u64, table: u64) -> u64 {
    table_filled::<0>(block, layout, table)
}

extern "system" fn table_filled_compute(block: u64, layout: u64, table: u64) -> u64 {
    table_filled::<1>(block, layout, table)
}

/// Detours the two functions that fill a transient descriptor table in the
/// image at `base`, and places the title's array of persistent tables, so
/// that the layer is told what each table a draw binds holds. Without them
/// (another build, or a detour not placed) no transient table is described
/// and every draw or dispatch that reads one is dropped: the layer has no
/// other way to a table's contents. Call before the title runs.
pub fn descriptor_tables(blake3_hex: &str, base: usize) {
    const WITHOUT: &str = "every draw or dispatch that reads a transient descriptor table is dropped";
    let Some(tables) = larp_game::hooks::hooks(blake3_hex).and_then(|h| h.descriptor_tables) else {
        tracing::error!("hook: none for this build (descriptor table fills): {WITHOUT}");
        return;
    };
    larp_hle::tablefill::persistent_tables(
        base + tables.objects,
        tables.count,
        base + tables.made,
        tables.layout_at,
        tables.table_at,
    );
    let fills = [
        ("descriptor_table_fill", table_filled_gfx as *const () as usize),
        ("cctx_descriptor_table_fill_impl", table_filled_compute as *const () as usize),
    ];
    for (((name, hook), f), original) in fills.into_iter().zip(&tables.fills).zip(&TABLE_FILLS) {
        // SAFETY: the table is for this exact image (its hash), mapped at
        // `base`, and no title code runs yet.
        match unsafe { larp_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, original) } {
            Ok(()) => tracing::debug!("hook: {name} at title+{:#x} (descriptor tables)", f.rva),
            Err(e) => tracing::error!("hook: {name} at title+{:#x} not placed: {e}; {WITHOUT}", f.rva),
        }
    }
}

/// The title's functions as they were, for the write-combined heap's
/// detours below.
#[cfg(feature = "diagnostics")]
static RING_LOCK: AtomicUsize = AtomicUsize::new(0);
static TEX_UNLOCK: AtomicUsize = AtomicUsize::new(0);
static RELEASE_PARTS: AtomicUsize = AtomicUsize::new(0);
static RING_FILL: AtomicUsize = AtomicUsize::new(0);
static BUFFER_RELEASE: AtomicUsize = AtomicUsize::new(0);
/// The functions that make rings whose members are taken, as they were.
static TAKEN_RINGS: [AtomicUsize; 4] = [const { AtomicUsize::new(0) }; 4];
/// The functions that make rings whose members are buffer objects, as they
/// were.
static OBJECT_RINGS: [AtomicUsize; 1] = [const { AtomicUsize::new(0) }; 1];
/// The open-lock diagnostic's rings: where their globals are, and their
/// offsets in the image (their names).
#[cfg(feature = "diagnostics")]
static WATCHED_RINGS: [(AtomicUsize, AtomicUsize); 2] = [const { (AtomicUsize::new(0), AtomicUsize::new(0)) }; 2];

/// A title buffer's fields the write-combined heap's events need, as
/// `larp_game::hooks::WcHeapWrites` lays them out, and its bind flags
/// (+0xE, two bytes) for the diagnostics.
///
/// # Safety
/// `resource` is a resource object the title passed to one of its
/// functions, alive for the call.
pub(crate) unsafe fn resource_at(resource: *const u8) -> larp_hle::wcheap::Resource {
    // SAFETY: by the contract, the object's header.
    unsafe {
        let count = resource.add(8).cast::<u32>().read_unaligned() as usize;
        let stride = (resource.add(0xC).cast::<u16>().read_unaligned() & 0xFFF) as usize;
        larp_hle::wcheap::Resource {
            mem_flags: resource.add(0x10).cast::<u16>().read_unaligned(),
            bind: resource.add(0xE).cast::<u16>().read_unaligned(),
            memory: resource.add(0x18).cast::<u64>().read_unaligned() as usize,
            len: count * stride,
        }
    }
}

/// A title lock as it is now (`title_tex_lock`).
///
/// # Safety
/// `lock` is a lock the title passed to one of its functions, alive for
/// the call; its resource, if not null, is alive too.
pub(crate) unsafe fn lock_at(lock: *const u8) -> larp_hle::wcheap::Lock {
    // SAFETY: by the contract, the lock's 64 bytes and its resource.
    unsafe {
        let resource = lock.add(0x30).cast::<u64>().read_unaligned() as *const u8;
        larp_hle::wcheap::Lock {
            ptr: lock.cast::<u64>().read_unaligned() as usize,
            size: lock.add(0x18).cast::<u32>().read_unaligned() as usize,
            mode: lock.add(0x3C).read(),
            resource: (!resource.is_null()).then(|| resource_at(resource)),
        }
    }
}

/// In place of `gbuf_ring_lock_write(ring, lock) -> bool` (diagnostics
/// builds): the function (which ends in `tex_lock`, told above), then a
/// lock of a watched ring is told to the open-lock diagnostic.
#[cfg(feature = "diagnostics")]
extern "system" fn ring_locked(ring: usize, lock: *mut u8) -> u64 {
    // SAFETY: as above, two arguments.
    let original: extern "system" fn(usize, *mut u8) -> u64 =
        unsafe { std::mem::transmute(RING_LOCK.load(Ordering::Acquire)) };
    let result = original(ring, lock);
    if result & 0xff != 0 {
        watched_ring_locked(ring, lock);
    }
    result
}

/// A ring lock that succeeded, if the ring is one the open-lock
/// diagnostic watches: its member locked, its members and its counter.
#[cfg(feature = "diagnostics")]
fn watched_ring_locked(ring: usize, lock: *const u8) {
    for (global, name) in &WATCHED_RINGS {
        let global = global.load(Ordering::Relaxed);
        // SAFETY: the title's global, eight bytes in its mapped image.
        if global == 0 || unsafe { (global as *const usize).read_volatile() } != ring {
            continue;
        }
        // SAFETY: the ring the title locked and the lock it passed, alive
        // for this call (`title_gpu_buffer_ring`: members +0, flags +0x18,
        // counter +0x20; the lock's resource +0x30; a member's memory
        // +0x18).
        unsafe {
            let ring_at = ring as *const u8;
            let count: u8 = if ring_at.add(0x18).cast::<u32>().read_unaligned() & 2 != 0 { 3 } else { 2 };
            let resource = lock.add(0x30).cast::<usize>().read_unaligned();
            let mut members = [0usize; 3];
            let mut member = None;
            for i in 0..count as usize {
                let buffer = ring_at.add(8 * i).cast::<usize>().read_unaligned();
                if buffer != 0 {
                    members[i] = (buffer as *const u8).add(0x18).cast::<usize>().read_unaligned();
                }
                if buffer == resource {
                    member = Some(i as u8);
                }
            }
            let counter = ring_at.add(0x20).cast::<u64>().read_unaligned();
            larp_hle::wcheap::watched_ring_locked(name.load(Ordering::Relaxed), ring, member, members, count, counter);
        }
        return;
    }
}

/// In place of `tex_unlock(lock)`: the end of the write window is told,
/// then the function runs with the lock's mode left for the Unmap it makes
/// (the texture events take it there: `tex_lock` never passes the mode to
/// the API), and the mode is taken back after it.
extern "system" fn tex_unlocking(lock: *mut u8) -> u64 {
    // SAFETY: as above, one argument; `rax` is passed back as it comes.
    let original: extern "system" fn(*mut u8) -> u64 =
        unsafe { std::mem::transmute(TEX_UNLOCK.load(Ordering::Acquire)) };
    // SAFETY: the lock the title passed, alive for this call.
    let l = unsafe { lock_at(lock) };
    larp_hle::wcheap::unlocking(l);
    larp_hle::texevents::unlocking(Some(l.mode));
    let result = original(lock);
    larp_hle::texevents::unlocking(None);
    result
}

/// In place of `gbuf_release(buffer)`: a buffer on borrowed memory is told
/// released (one that owns its memory is told by `gbuf_release_parts`,
/// which this calls) and a buffer over streamed memory ended, its piece
/// with it (`larp_gpu::pieces`: this is where the title ends a buffer
/// object's resource, from every class's destructor and for an object it
/// makes again); then the function runs.
extern "system" fn buffer_released(buffer: *const u8) -> u64 {
    // SAFETY: as above, one argument; `rax` passed back.
    let original: extern "system" fn(*const u8) -> u64 =
        unsafe { std::mem::transmute(BUFFER_RELEASE.load(Ordering::Acquire)) };
    // SAFETY: the buffer the title passed, alive for this call.
    let resource = unsafe { resource_at(buffer) };
    larp_hle::pieces::ended(buffer as usize, resource.memory);
    larp_hle::wcheap::buffer_releasing(resource);
    original(buffer)
}

/// In place of `gbuf_ring_fill(ring, flags, factory) -> bool`: the buffers
/// created while it runs on this thread are ring members.
extern "system" fn ring_filled(ring: *mut u8, flags: u32, factory: *const u8) -> u64 {
    // SAFETY: as above, three arguments; `rax` passed back.
    let original: extern "system" fn(*mut u8, u32, *const u8) -> u64 =
        unsafe { std::mem::transmute(RING_FILL.load(Ordering::Acquire)) };
    larp_hle::wcheap::ring_filling(true);
    let result = original(ring, flags, factory);
    larp_hle::wcheap::ring_filling(false);
    result
}

/// In place of function `N` of those that make rings whose members are
/// taken (at most three arguments; the four argument registers are passed
/// as found): the ring members made while it runs on this thread are the
/// GPU's.
extern "system" fn taken_rings_made<const N: usize>(a: u64, b: u64, c: u64, d: u64) -> u64 {
    // SAFETY: the function as it was; `rax` passed back.
    let original: extern "system" fn(u64, u64, u64, u64) -> u64 =
        unsafe { std::mem::transmute(TAKEN_RINGS[N].load(Ordering::Acquire)) };
    larp_hle::wcheap::taken_rings_making(true);
    let result = original(a, b, c, d);
    larp_hle::wcheap::taken_rings_making(false);
    result
}

/// In place of function `N` of those that make rings whose members are
/// buffer objects despite their bind (at most three arguments; the four
/// argument registers are passed as found): the ring members made while it
/// runs on this thread are in the CPU-written class.
extern "system" fn object_rings_made<const N: usize>(a: u64, b: u64, c: u64, d: u64) -> u64 {
    // SAFETY: the function as it was; `rax` passed back.
    let original: extern "system" fn(u64, u64, u64, u64) -> u64 =
        unsafe { std::mem::transmute(OBJECT_RINGS[N].load(Ordering::Acquire)) };
    larp_hle::wcheap::object_rings_making(true);
    let result = original(a, b, c, d);
    larp_hle::wcheap::object_rings_making(false);
    result
}

/// In place of `gbuf_release_parts(parts)`: the buffer's memory is told
/// released, then the function gives it back.
extern "system" fn buffer_parts_released(parts: *const u8) -> u64 {
    // SAFETY: as above, one argument; `rax` passed back.
    let original: extern "system" fn(*const u8) -> u64 =
        unsafe { std::mem::transmute(RELEASE_PARTS.load(Ordering::Acquire)) };
    // SAFETY: the parts record the title passed, alive for this call.
    let (memory, cpu_kind) =
        unsafe { (parts.add(0x18).cast::<u64>().read_unaligned() as usize, parts.add(0x10).read()) };
    larp_hle::wcheap::released(memory, cpu_kind);
    original(parts)
}

/// Detours the write-combined heap's write windows (`gbuf_ring_lock_write`,
/// `tex_unlock`) and its buffers' release in the image at `base`, if it is
/// a build we have them for, and has the replacements of `tex_lock` and
/// `gbuf_create_resource` tell their events (`crate::pieces`): what they
/// say makes buffers there final for the host copies
/// (`larp_gpu::wcheap`). Call before the title runs.
pub fn wcheap_final(blake3_hex: &str, base: usize) {
    let Some(writes) = larp_game::hooks::hooks(blake3_hex).and_then(|h| h.wcheap) else {
        tracing::warn!("hook: none for this build (write-combined heap): nothing in the write-combined heap is final");
        return;
    };
    // The ends first: the release (without it a range would stay final
    // over memory handed to another owner), the unlock, then the lock's
    // event and the ring fill, then the creation's event. A failure leaves
    // the rest unplaced, and what is placed makes nothing final without
    // what follows it. The ring fill goes before the creation's event:
    // without it a ring member could not be told apart from a buffer the GPU
    // is given, and no creation is seen.
    let detours = [
        ("gbuf_release_parts", &writes.release, buffer_parts_released as *const () as usize, &RELEASE_PARTS),
        ("tex_unlock", &writes.unlock, tex_unlocking as *const () as usize, &TEX_UNLOCK),
        ("gbuf_ring_fill", &writes.ring_fill, ring_filled as *const () as usize, &RING_FILL),
    ];
    for (i, (name, f, hook, original)) in detours.into_iter().enumerate() {
        // SAFETY: the table is for this exact image (its hash), mapped at
        // `base`, and no title code runs yet.
        match unsafe { larp_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, original) } {
            Ok(()) => tracing::debug!("hook: {name} at title+{:#x} (write-combined heap)", f.rva),
            Err(e) => {
                tracing::warn!(
                    "hook: {name} at title+{:#x} not placed: {e}; the hooks after it are not placed \
                     (write-combined heap)",
                    f.rva
                );
                if i == 2 {
                    crate::pieces::wcheap_hooked(false);
                }
                return;
            }
        }
    }
    crate::pieces::wcheap_hooked(true);
    // The rings whose members are taken: without a hook its rings'
    // members are mirrored ring members, as every other ring's.
    let hooks = [
        taken_rings_made::<0> as *const () as usize,
        taken_rings_made::<1> as *const () as usize,
        taken_rings_made::<2> as *const () as usize,
        taken_rings_made::<3> as *const () as usize,
    ];
    for ((f, hook), original) in writes.taken_rings.iter().zip(hooks).zip(&TAKEN_RINGS) {
        // SAFETY: as above.
        match unsafe { larp_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, original) } {
            Ok(()) => tracing::debug!("hook: a creation of taken rings at title+{:#x} (write-combined heap)", f.rva),
            Err(e) => tracing::warn!(
                "hook: a creation of taken rings at title+{:#x} not placed: {e}; its rings' members are \
                 mirrored (write-combined heap)",
                f.rva
            ),
        }
    }
    // The rings whose members are buffer objects: without a hook its rings'
    // members are mirrored ring members, as every other ring's with a
    // copy-destination bind.
    let hooks = [object_rings_made::<0> as *const () as usize];
    for ((f, hook), original) in writes.object_rings.iter().zip(hooks).zip(&OBJECT_RINGS) {
        // SAFETY: as above.
        match unsafe { larp_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, original) } {
            Ok(()) => tracing::debug!("hook: a creation of object rings at title+{:#x} (write-combined heap)", f.rva),
            Err(e) => tracing::warn!(
                "hook: a creation of object rings at title+{:#x} not placed: {e}; its rings' members are \
                 mirrored (write-combined heap)",
                f.rva
            ),
        }
    }
    // The open-lock diagnostic's rings and its detour of the ring lock.
    #[cfg(feature = "diagnostics")]
    {
        let watched = &writes.watched_rings;
        for ((global, name), &rva) in WATCHED_RINGS.iter().zip(watched.rings) {
            global.store(base + rva, Ordering::Relaxed);
            name.store(rva, Ordering::Relaxed);
        }
        larp_hle::wcheap::watch_rings(larp_hle::wcheap::RingWatch {
            tls_index: larp_loader::title_tls_index(),
            flags_at: watched.thread_flags,
            flags_mask: watched.thread_mask,
            live_counter: base + watched.live_counter,
            snapshot_counter: base + watched.snapshot_counter,
        });
        let f = &writes.ring_lock;
        let hook = ring_locked as *const () as usize;
        // SAFETY: as above.
        match unsafe { larp_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, &RING_LOCK) } {
            Ok(()) => tracing::debug!("hook: gbuf_ring_lock_write at title+{:#x} (write-combined heap, diagnostics)", f.rva),
            Err(e) => tracing::debug!(
                "hook: gbuf_ring_lock_write at title+{:#x} not placed: {e}; the watched rings' line is empty \
                 (write-combined heap, diagnostics)",
                f.rva
            ),
        }
    }
    // The release of a buffer on borrowed memory: without it no such
    // buffer is registered (`larp_gpu::wcheap::created_borrowed`), and
    // a piece ends only when its object is made again or the allocator
    // takes its memory back (so too where a failure above left this
    // unplaced).
    let f = &writes.buffer_release;
    let hook = buffer_released as *const () as usize;
    // SAFETY: as above.
    match unsafe { larp_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, &BUFFER_RELEASE) } {
        Ok(()) => {
            larp_hle::wcheap::borrowed_releases_seen();
            tracing::debug!("hook: gbuf_release at title+{:#x} (write-combined heap; a piece's end)", f.rva);
        }
        Err(e) => tracing::warn!(
            "hook: gbuf_release at title+{:#x} not placed: {e}; no buffer on borrowed memory is registered \
             (write-combined heap), and no piece ends with its buffer object",
            f.rva
        ),
    }
}

/// The title's upscaler pick as it was, and where its caps are.
static PICK_MODE: AtomicUsize = AtomicUsize::new(0);
static UPSCALER_CAPS: AtomicUsize = AtomicUsize::new(0);

/// Maps the title's native upscaler mode pick using its capability byte and whether
/// a PC upscaler (DLSS/FSR) is answering in this run.
fn map_upscaler_mode(picked: u32, caps: u8, pc_upscaler_answers: bool) -> u32 {
    if pc_upscaler_answers {
        if picked == 6 && caps & 0x40 != 0 { 7 } else { picked }
    } else if picked == 7 {
        6
    } else {
        picked
    }
}

/// In place of `frame_upscaler_pick_mode() -> u32`: the function itself,
/// then where it picked the title's own upscaler (6) on a device that is
/// not a Series S, FidelityFX (7) under the same condition on the caps as
/// its Series S branch (0x40), read after the call (it fills them on first
/// use), while the settings have DLSS or FSR as the title last took them
/// (`larp_gpu::dlss` `answers`). FidelityFX is then answered by that.
/// When no PC upscaler answers (or the settings chose the title's own),
/// a native Series S FidelityFX pick (7) falls back to the title's own
/// TAA2 (6) so the console's un-translatable FSR4 shaders are not invoked.
extern "system" fn upscaler_mode_picked() -> u32 {
    // SAFETY: what the detour stored before this could be reached: the
    // function as it was, which takes nothing and returns the mode in eax.
    let original: extern "system" fn() -> u32 = unsafe { std::mem::transmute(PICK_MODE.load(Ordering::Acquire)) };
    let picked = original();
    // SAFETY: the title's global, a byte in its mapped image.
    let caps = unsafe { (UPSCALER_CAPS.load(Ordering::Relaxed) as *const u8).read_volatile() };
    let answered = map_upscaler_mode(picked, caps, larp_hle::dlss::answers());
    larp_hle::dlss::mode_picked(picked, answered);
    answered
}

/// The title's viewport records, as addresses ([`camera_source`]).
static VIEWPORTS: std::sync::OnceLock<(larp_game::hooks::Viewports, usize, u32)> = std::sync::OnceLock::new();

/// The calling thread's block of the title's static thread-local data.
/// The title's code reads it as slot 0 of the thread's TLS array (it was
/// built as the process's executable); the loader maps the title as a
/// library with a TLS index of its own and redirects those loads
/// (`larp_loader::title_tls_index`), so code of ours that does what a
/// title function does takes the block from that index. Slot 0 is another
/// module's block: a write at a title offset there lands past its end, in
/// whatever the heap put behind it.
pub(crate) fn title_tls_block() -> usize {
    let array: usize;
    // SAFETY: reads the TEB's pointer to the calling thread's TLS array.
    unsafe { std::arch::asm!("mov {}, gs:[0x58]", out(reg) array, options(nostack, readonly, preserves_flags)) };
    let index = larp_loader::title_tls_index().unwrap_or(0) as usize;
    // SAFETY: the array has a slot for every TLS index of the process.
    unsafe { ((array + index * 8) as *const usize).read() }
}

/// The camera of the frame the calling thread draws, from the title's
/// viewport record: the one `pass_postfx_chain_q` takes its upscaler's
/// planes and field of view from, picked as it picks it (by the thread's
/// flags). For frame generation (`larp_gpu::dlssfg`), which checks it
/// against the dispatch.
fn camera() -> Option<larp_hle::dlssfg::Camera> {
    let (v, base, tls_index) = VIEWPORTS.get()?;
    let array: usize;
    // SAFETY: reads the TEB's pointer to the calling thread's TLS array.
    unsafe { std::arch::asm!("mov {}, gs:[0x58]", out(reg) array, options(nostack, readonly, preserves_flags)) };
    if array == 0 {
        return None;
    }
    // SAFETY: the thread's TLS array and, if the thread has one, the
    // title's static block in it (the dispatch is recorded by a thread of
    // the title's); the title's globals in its mapped image, the index
    // bounded so that the record read is inside it.
    unsafe {
        let block = ((array + 8 * *tls_index as usize) as *const usize).read();
        if block == 0 {
            return None;
        }
        let flags = ((block + v.thread_flags) as *const u32).read_unaligned();
        let index = ((base + v.index[usize::from(flags & v.thread_mask != 0)]) as *const i32).read_volatile();
        if !(0..16).contains(&index) {
            return None;
        }
        let record = base + v.table + index as usize * v.record;
        let matrix = ((record + v.camera) as *const [[f32; 4]; 4]).read_volatile();
        let [near, far, fov_degrees, aspect] = ((record + v.perspective) as *const [f32; 4]).read_volatile();
        Some(larp_hle::dlssfg::Camera { matrix, near, far, fov_degrees, aspect })
    }
}

/// Gives frame generation the title's camera, if this build's viewport
/// records are known; false if not. Call before the title runs.
pub fn camera_source(blake3_hex: &str, base: usize) -> bool {
    let Some(viewports) = larp_game::hooks::hooks(blake3_hex).and_then(|h| h.viewports) else {
        return false;
    };
    let Some(tls_index) = larp_loader::title_tls_index() else {
        return false;
    };
    let _ = VIEWPORTS.set((viewports, base, tls_index));
    larp_hle::dlssfg::set_camera_source(camera);
    true
}

/// The FidelityFX object's render size as it was.
static FSR_RENDER_SIZE: AtomicUsize = AtomicUsize::new(0);

/// The frame reset's callback that sets the sizes, as it was.
static RESET_SIZES: AtomicUsize = AtomicUsize::new(0);

/// The virtual HUD needs the frame boundary even when no external upscaler
/// is available. Reuse an upscaler-installed hook if one already exists.
pub fn frame_reset_for_hud(base: usize, mode: &larp_game::hooks::UpscalerMode) -> bool {
    if POST_FRAME_TOKEN.load(Ordering::Acquire) == 0 {
        tracing::warn!("HUD frame reset unavailable: render frame hook was not installed");
        return false;
    }
    if RESET_SIZES.load(Ordering::Acquire) != 0 {
        return true;
    }
    let f = &mode.reset_sizes;
    // SAFETY: this verified build's function is patched before title threads start.
    match unsafe { larp_loader::detour(base + f.rva, f.entry, f.rip_relative, reset_sizes as *const () as usize, &RESET_SIZES) } {
        Ok(()) => {
            larp_hle::dlss::reset_hooked(base + mode.reset_request);
            true
        }
        Err(e) => {
            tracing::warn!("HUD frame reset hook at title+{:#x} not placed: {e}", f.rva);
            false
        }
    }
}

/// In place of `frame_reset_cb_output_render_size()`: what the settings ask
/// of the upscaler is taken (`larp_gpu::dlss` `resetting`), then the function
/// itself, which asks the upscaler's pick and render size, as does every
/// callback of the reset after it.
extern "system" fn reset_sizes() {
    larp_hle::dlss::resetting();
    crate::hud_virtual::resetting();
    // SAFETY: what the detour stored before this could be reached: the
    // function as it was, which takes nothing and returns nothing.
    let original: extern "system" fn() = unsafe { std::mem::transmute(RESET_SIZES.load(Ordering::Acquire)) };
    original()
}

/// In place of `frame_upscaler_fsr_render_size`: the function itself, then
/// a render size of ours over its results. On a device that is not a
/// Series S the function gives the output size, which no state of the
/// title renders at (its own upscaler renders at 0.6667 of the output on
/// both consoles, its Series S branch here too) and whose render targets
/// the title's write-combined heap has no room for.
/// The render size on the path DLSS or FSR answers is the part of the output size
/// the settings ask for, on the title's grid (`larp_gpu::dlss`
/// `render_size`); the title's own on its consoles is 0.6667, DLSS Quality.
extern "system" fn fsr_render_size(fsr: usize, width: *mut i32, height: *mut i32, out_width: i32, out_height: i32) -> i32 {
    type Original = extern "system" fn(usize, *mut i32, *mut i32, i32, i32) -> i32;
    // SAFETY: what the detour stored before this could be reached: the
    // function as it was.
    let original: Original = unsafe { std::mem::transmute(FSR_RENDER_SIZE.load(Ordering::Acquire)) };
    original(fsr, width, height, out_width, out_height);
    let (w, h) = larp_hle::dlss::render_size(out_width, out_height);
    // SAFETY: the two results the title's function has just written.
    unsafe {
        width.write(w);
        height.write(h);
    }
    h
}

/// Detours only `frame_upscaler_pick_mode` in the image at `base` so that
/// Series S falls back from FidelityFX (7) to the title's own TAA2 (6)
/// when no PC upscaler is active (`LARP_UPSCALER=off` or none ready).
pub fn upscaler_mode_pick_only(base: usize, mode: &larp_game::hooks::UpscalerMode) -> bool {
    if PICK_MODE.load(Ordering::Acquire) != 0 {
        return true;
    }
    UPSCALER_CAPS.store(base + mode.caps, Ordering::Relaxed);
    let f = &mode.pick;
    let entry = upscaler_mode_picked as *const () as usize;
    // SAFETY: the table is for this exact image (its hash), mapped at
    // `base`, and no title code runs yet.
    match unsafe { larp_loader::detour(base + f.rva, f.entry, f.rip_relative, entry, &PICK_MODE) } {
        Ok(()) => {
            tracing::debug!(
                "hook: frame_upscaler_pick_mode at title+{:#x}: fallback to the title's own upscaler when PC upscalers are off",
                f.rva
            );
            true
        }
        Err(e) => {
            tracing::warn!("upscaler: frame_upscaler_pick_mode at title+{:#x} not placed: {e}", f.rva);
            false
        }
    }
}

/// Detours the title's upscaler pick in the image at `base` so that the
/// FidelityFX path is taken (`LARP_UPSCALER`), and that path's render size;
/// false if not placed, which leaves the pick as it was. Call before the
/// title runs.
pub fn upscaler_mode(base: usize, mode: &larp_game::hooks::UpscalerMode) -> bool {
    UPSCALER_CAPS.store(base + mode.caps, Ordering::Relaxed);
    // The render size first: the path is not taken without it.
    let f = &mode.render_size;
    let entry = fsr_render_size as *const () as usize;
    // SAFETY: the table is for this exact image (its hash), mapped at
    // `base`, and no title code runs yet.
    match unsafe { larp_loader::detour(base + f.rva, f.entry, f.rip_relative, entry, &FSR_RENDER_SIZE) } {
        Ok(()) => tracing::debug!(
            "hook: frame_upscaler_fsr_render_size at title+{:#x} (LARP_UPSCALER): the settings' part of the output size",
            f.rva
        ),
        Err(e) => {
            println!("dlss           not used: frame_upscaler_fsr_render_size at title+{:#x} not placed: {e}", f.rva);
            larp_hle::dlss::not_used("a hook of the title's upscaler was not placed");
            return false;
        }
    }
    let f = &mode.pick;
    let entry = upscaler_mode_picked as *const () as usize;
    // SAFETY: the table is for this exact image (its hash), mapped at
    // `base`, and no title code runs yet.
    match unsafe { larp_loader::detour(base + f.rva, f.entry, f.rip_relative, entry, &PICK_MODE) } {
        Ok(()) => {
            tracing::debug!(
                "hook: frame_upscaler_pick_mode at title+{:#x} (LARP_UPSCALER): the FidelityFX path, answered by DLSS or FSR",
                f.rva
            );
            // The frame reset last: a change of the settings while the
            // title runs needs it, the start does not.
            let f = &mode.reset_sizes;
            let entry = reset_sizes as *const () as usize;
            // SAFETY: as above.
            match unsafe { larp_loader::detour(base + f.rva, f.entry, f.rip_relative, entry, &RESET_SIZES) } {
                Ok(()) => {
                    larp_hle::dlss::reset_hooked(base + mode.reset_request);
                    tracing::debug!(
                        "hook: frame_reset_cb_output_render_size at title+{:#x} (LARP_UPSCALER): the settings' \
                         upscaler and render size taken at the title's frame reset",
                        f.rva
                    );
                }
                Err(e) => tracing::warn!(
                    "upscaler: frame_reset_cb_output_render_size at title+{:#x} not placed: {e}; a change of upscaler \
                     or its render size waits for the next start",
                    f.rva
                ),
            }
            true
        }
        Err(e) => {
            println!("dlss           not used: frame_upscaler_pick_mode at title+{:#x} not placed: {e}", f.rva);
            larp_hle::dlss::not_used("a hook of the title's upscaler was not placed");
            false
        }
    }
}

/// `xmem_alloc_wc_256_or_break` and `xmem_free_bvh` as they were.
static BVH_ALLOC: AtomicUsize = AtomicUsize::new(0);
static BVH_FREE: AtomicUsize = AtomicUsize::new(0);

/// In place of `xmem_alloc_wc_256_or_break(size)`: a host buffer's card address
/// (`larp_gpu::bvh::structure_block`), or what the function as it was makes, a block of the
/// write-combined heap.
extern "system" fn bvh_alloc(size: u64) -> u64 {
    larp_hle::bvh::structure_block(size, |size| {
        // SAFETY: the function as it was, which takes the size and returns the address.
        let original: extern "system" fn(u64) -> u64 =
            unsafe { std::mem::transmute(BVH_ALLOC.load(Ordering::Acquire)) };
        original(size)
    })
}

/// In place of `xmem_free_bvh(memory)`: the layer ends what it holds at the address
/// (`larp_gpu::bvh::structure_freed`), then the function as it was gives the memory back
/// unless it was a buffer of the layer's. The function returns nothing (it ends in jumps to
/// the two frees, or returns what a test left in `rax`; the callers read in the database call
/// it for nothing back), so 0 stands for it when it does not run.
extern "system" fn bvh_freed(memory: u64) -> u64 {
    if !larp_hle::bvh::structure_freed(memory) {
        return 0;
    }
    // SAFETY: the function as it was, which takes the address; its `rax` is passed back.
    let original: extern "system" fn(u64) -> u64 = unsafe { std::mem::transmute(BVH_FREE.load(Ordering::Acquire)) };
    original(memory)
}

/// Detours `xmem_alloc_wc_256_or_break` and `xmem_free_bvh` in the image at `base`, both or
/// neither (both entries compared first), and gives `larp_gpu::bvh` the structure arena's
/// global and the allocation-failure counts. True when both are in place: only then may the
/// builder's imports be hooked (`run.rs` `bvh_builder`), so that the title's structure memory
/// is the layer's buffers exactly when the layer builds the title's structures. Until the
/// imports are hooked the detours run the functions as they were. Call before the title runs.
pub fn bvh_memory(blake3_hex: &str, base: usize) -> bool {
    let hooks = larp_game::hooks::hooks(blake3_hex);
    let (Some(alloc), Some(free), Some(arena)) =
        (hooks.and_then(|h| h.bvh_alloc), hooks.and_then(|h| h.bvh_free), hooks.and_then(|h| h.bvh_arena))
    else {
        tracing::warn!("hook: none for this build (xmem_alloc_wc_256_or_break, xmem_free_bvh, g_mem_bvh_arena_q)");
        return false;
    };
    // SAFETY: the image is mapped at `base`; each entry's bytes are read.
    let differs = [("xmem_alloc_wc_256_or_break", alloc), ("xmem_free_bvh", free)]
        .into_iter()
        .find(|(_, f)| unsafe { std::slice::from_raw_parts((base + f.rva) as *const u8, f.entry.len()) } != f.entry);
    if let Some((name, f)) = differs {
        tracing::warn!("hook: {name} at title+{:#x} is not the code the table names", f.rva);
        return false;
    }
    larp_hle::bvh::arena_at(base + arena, hooks.and_then(|h| h.bvh_alloc_fail).map(|rva| base + rva));
    let placed = [
        ("xmem_alloc_wc_256_or_break", alloc, bvh_alloc as *const () as usize, &BVH_ALLOC),
        ("xmem_free_bvh", free, bvh_freed as *const () as usize, &BVH_FREE),
    ];
    for (name, f, hook, original) in placed {
        // SAFETY: the table is for this exact image (its hash), mapped at `base`, its entry
        // compared above, and no title code runs yet. A detour placed before the other fails
        // runs the function as it was until the imports are hooked, which they then are not.
        match unsafe { larp_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, original) } {
            Ok(()) => tracing::debug!("hook: {name} at title+{:#x} (host ray tracing)", f.rva),
            Err(e) => {
                tracing::warn!("hook: {name} at title+{:#x} not placed: {e}", f.rva);
                return false;
            }
        }
    }
    true
}

/// `desc_view_pool_free` as it was.
static VIEW_POOL_FREE: AtomicUsize = AtomicUsize::new(0);

/// In place of `desc_view_pool_free(slot)`: the layer is told that the
/// slot is no texture's any more; the slot's record is made to read as no
/// view and the slot is held back from the title's pool until no list in
/// flight can name it, when the function as it was pushes it
/// (`larp_gpu::slotfree`); then the layer is told that the slot holds no
/// view (`larp_gpu::descriptor`). The function's `rax` was its
/// compare-and-exchange's leftover, which no caller reads:
/// `desc_view_free_slot` and `gbuf_release_parts` return nothing, and
/// `desc_view_free_slot_nocheck` leaves `rax` as it came when the view has
/// no slot.
extern "system" fn view_pool_freed(slot: u64) -> u64 {
    larp_hle::view_slot_freeing(slot);
    larp_hle::slotfree::defer(slot);
    larp_hle::view_slot_freed(slot);
    0
}

/// Detours `desc_view_pool_free` in the image at `base`, if it is a build
/// we have it for: a view slot the title frees is told to the layer, which
/// no device call does. Call before the title runs.
pub fn view_pool_free(blake3_hex: &str, base: usize) {
    const WITHOUT: &str = "a freed view slot is found by the sweep of the buffer views picked by index";
    let Some(f) = larp_game::hooks::hooks(blake3_hex).and_then(|h| h.view_pool_free) else {
        tracing::warn!("hook: none for this build (desc_view_pool_free): {WITHOUT}");
        return;
    };
    // SAFETY: the table is for this exact image (its hash), mapped at `base`, and no title
    // code runs yet.
    match unsafe { larp_loader::detour(base + f.rva, f.entry, f.rip_relative, view_pool_freed as *const () as usize, &VIEW_POOL_FREE) } {
        Ok(()) => {
            larp_hle::slotfree::placed(VIEW_POOL_FREE.load(Ordering::Acquire));
            tracing::debug!("hook: desc_view_pool_free at title+{:#x} (freed view slots, held back from the pool)", f.rva);
        }
        Err(e) => tracing::warn!("hook: desc_view_pool_free at title+{:#x} not placed: {e}; {WITHOUT}", f.rva),
    }
}

/// In place of `tex_stream_band_from_thresholds(d2, thresholds, n, scale)`:
/// the title's band (`larp_game::hooks` `Hooks::stream_band` has its
/// rule), less the levels the texture detail asks for
/// (`larp_hle::cardmem::texture_drop`), at least 0.
///
/// The title asks for a texture's levels by band, one mip level a band, 3
/// the finest, from its distance against thresholds four times apart (two
/// times in distance). So every band less k is every streamed texture asked
/// for k levels coarser at every distance: the finest k levels of those
/// near the camera, and as far out as their bands reach. Scaling the
/// thresholds instead (the title's free-memory scale, the view's scale
/// terms) moves the bands outward but leaves the nearest textures whole, and
/// misses paths that build thresholds without that term or shrinks the
/// range of entities streamed at all. The title drops the
/// levels through its own jobs and sets its own views; a texture whose
/// class has fewer levels is capped by the title after this, as before.
extern "system" fn stream_band(d2: f32, thresholds: *const f32, n: u32, scale: f32) -> u32 {
    let x = d2 * scale;
    // With none the title reads nothing (the pointer need not be one).
    let i = if n == 0 {
        0
    } else {
        // SAFETY: the title's `n` thresholds, as the function it replaces
        // reads them.
        let thresholds = unsafe { std::slice::from_raw_parts(thresholds, n as usize) };
        thresholds.iter().position(|&t| t > x).unwrap_or(n as usize)
    };
    let band = 3u32.saturating_sub(i as u32);
    band.saturating_sub(larp_hle::cardmem::texture_drop())
}

/// Replaces the title's band choice of streamed textures in the image at
/// `base` ([`stream_band`]), if it is a build we have it for: the texture
/// detail of the menu then takes effect. Call before the title runs.
pub fn stream_band_choice(blake3_hex: &str, base: usize) {
    const WITHOUT: &str = "the texture detail option does nothing";
    let Some(f) = larp_game::hooks::hooks(blake3_hex).and_then(|h| h.stream_band) else {
        tracing::warn!("hook: none for this build (tex_stream_band_from_thresholds): {WITHOUT}");
        return;
    };
    // SAFETY: the table is for this exact image (its hash), mapped at `base`, its entry compared by
    // the call; the replacement has the function's signature and no title code runs yet.
    match unsafe { larp_loader::replace(base + f.rva, f.entry, stream_band as *const () as usize) } {
        Ok(()) => {
            larp_hle::cardmem::texture_drop_placed();
            tracing::debug!("hook: tex_stream_band_from_thresholds at title+{:#x} replaced (texture detail)", f.rva);
        }
        Err(e) => tracing::warn!("hook: tex_stream_band_from_thresholds at title+{:#x} not replaced: {e}; {WITHOUT}", f.rva),
    }
}

/// `frame_settings_mgr_apply` and `frame_settings_mgr_update` as they were.
static SETTINGS_APPLY: AtomicUsize = AtomicUsize::new(0);
#[cfg(feature = "diagnostics")]
static SETTINGS_UPDATE: AtomicUsize = AtomicUsize::new(0);
/// `frame_settings_mgr_needs_update` as it was.
static SETTINGS_ASK: AtomicUsize = AtomicUsize::new(0);

/// In place of `frame_settings_mgr_apply(manager, settings, flag)`: the
/// layer's settings go into the block (`larp_hle::settings`), then the
/// function applies it. Every reader of the settings reads them from the
/// block this makes current.
extern "system" fn settings_applied(manager: usize, settings: usize, flag: u32) -> u64 {
    // SAFETY: the title's settings block, 0x6F8 bytes, which it is about to
    // read whole on this thread.
    unsafe { larp_hle::settings::applying(settings as *mut u8) };
    // SAFETY: the function as it was, with its own arguments.
    let original: extern "system" fn(usize, usize, u32) -> u64 =
        unsafe { std::mem::transmute(SETTINGS_APPLY.load(Ordering::Acquire)) };
    original(manager, settings, flag)
}

/// In place of `frame_settings_mgr_update(manager)`, in a diagnostics
/// build: counted (`larp_hle::settings`). The function takes its one
/// argument in rcx and returns in al.
#[cfg(feature = "diagnostics")]
extern "system" fn settings_updated(manager: usize) -> u64 {
    // SAFETY: the title's settings manager.
    unsafe { larp_hle::settings::updating(manager) };
    // SAFETY: the function as it was, with its argument.
    let original: extern "system" fn(usize) -> u64 = unsafe { std::mem::transmute(SETTINGS_UPDATE.load(Ordering::Acquire)) };
    original(manager)
}

/// In place of `frame_settings_mgr_needs_update(manager)`, the condition
/// of the update's node: a change of the layer's settings that takes
/// effect in this run goes to the manager's set first
/// (`larp_hle::settings::asking`), then the condition answers with what
/// the set left pending. One argument in rcx; `al` returned.
extern "system" fn settings_asked(manager: usize) -> u64 {
    // SAFETY: the title's settings manager, at the entry of its update's
    // condition.
    unsafe { larp_hle::settings::asking(manager) };
    // SAFETY: the function as it was, with its argument.
    let original: extern "system" fn(usize) -> u64 = unsafe { std::mem::transmute(SETTINGS_ASK.load(Ordering::Acquire)) };
    original(manager)
}

/// `pass_rain_collision_render_prepare_q` as it was.
static RAIN_PREPARE: AtomicUsize = AtomicUsize::new(0);

/// In place of `pass_rain_collision_render_prepare_q(phase)`: the function
/// copies the phase's view for its depth draws, then the layer copies the
/// height range that goes with that view (`larp_hle::rainrange`).
extern "system" fn rain_collision_prepared(phase: usize) -> u64 {
    // SAFETY: the function as it was, with its own argument.
    let original: extern "system" fn(usize) -> u64 = unsafe { std::mem::transmute(RAIN_PREPARE.load(Ordering::Acquire)) };
    let result = original(phase);
    // SAFETY: the rain collision phase object, whose prepare this is.
    unsafe { larp_hle::rainrange::prepared(phase) };
    result
}

/// In place of `pass_rain_collision_phase_get()` at the height map build's
/// two calls: the load after each reads the copy's top or bottom.
extern "system" fn rain_height_range_read() -> usize {
    larp_hle::rainrange::read()
}

/// Detours the rain collision phase's prepare and retargets the height
/// map build's two reads of the phase's height range in the image at
/// `base`, if it is a build we have them for: the build then turns a
/// frame's depth into heights with the range that depth was drawn with,
/// not with what the next tick has made of it (`larp_hle::rainrange`).
/// Call before the title runs.
pub fn rain_height_range(blake3_hex: &str, base: usize) {
    const WITHOUT: &str = "the height map's build reads the range as the tick leaves it (heights off for a frame when it changes)";
    let Some(r) = larp_game::hooks::hooks(blake3_hex).and_then(|h| h.rain_height_range.as_ref()) else {
        tracing::warn!("hook: none for this build (rain height range): {WITHOUT}");
        return;
    };
    for site in &r.reads {
        // SAFETY: the table is for this exact image (its hash), mapped at `base`.
        if unsafe { std::slice::from_raw_parts((base + site.rva) as *const u8, 5) } != site.bytes {
            tracing::warn!("hook: the height map build's call at title+{:#x} is not the code the table names: {WITHOUT}", site.rva);
            return;
        }
    }
    larp_hle::rainrange::hooked(r);
    let f = &r.prepare;
    // SAFETY: the table is for this exact image (its hash), mapped at `base`, and no title
    // code runs yet.
    match unsafe {
        larp_loader::detour(base + f.rva, f.entry, f.rip_relative, rain_collision_prepared as *const () as usize, &RAIN_PREPARE)
    } {
        Ok(()) => tracing::debug!("hook: pass_rain_collision_render_prepare_q at title+{:#x} (the height range copied with the view)", f.rva),
        Err(e) => {
            tracing::warn!("hook: pass_rain_collision_render_prepare_q at title+{:#x} not placed: {e}; {WITHOUT}", f.rva);
            return;
        }
    }
    for site in &r.reads {
        // SAFETY: a direct call of this exact image, compared above; the hook has the called
        // function's signature; no title code runs yet.
        match unsafe { larp_loader::call_site(base + site.rva, &site.bytes, rain_height_range_read as *const () as usize) } {
            Ok(()) => tracing::debug!("hook: the height map build's call at title+{:#x} reads the copied height range", site.rva),
            Err(e) => panic!(
                "the height map build's call at title+{:#x} not changed after it was compared: {e}; its two reads would \
                 be of different ranges",
                site.rva
            ),
        }
    }
}

/// Detours the title's settings apply and its settings manager's update
/// in the image at `base`, if it is a build we have them for: the layer's
/// settings (the settings file and the menu, `larp_hle::settings`,
/// among them the frame-rate cap of `LARP_FRAME_RATE`) reach the title
/// at its own points. Call before the title runs, after the settings are
/// loaded.
pub fn settings(blake3_hex: &str, base: usize) {
    let Some(m) = larp_game::hooks::hooks(blake3_hex).and_then(|h| h.settings.as_ref()) else {
        tracing::warn!("hook: none for this build (frame_settings_mgr_apply): the title's settings are not changed");
        return;
    };
    let f = &m.apply;
    // SAFETY: the table is for this exact image (its hash), mapped at `base`, and no title
    // code runs yet.
    match unsafe {
        larp_loader::detour(base + f.rva, f.entry, f.rip_relative, settings_applied as *const () as usize, &SETTINGS_APPLY)
    } {
        Ok(()) => tracing::debug!("hook: frame_settings_mgr_apply at title+{:#x} (settings)", f.rva),
        Err(e) => {
            tracing::warn!("settings: frame_settings_mgr_apply at title+{:#x} not placed: {e}; the title's settings are not changed", f.rva);
            return;
        }
    }
    let f = &m.needs_update;
    // SAFETY: as above.
    let live = match unsafe {
        larp_loader::detour(base + f.rva, f.entry, f.rip_relative, settings_asked as *const () as usize, &SETTINGS_ASK)
    } {
        Ok(()) => {
            tracing::debug!("hook: frame_settings_mgr_needs_update at title+{:#x} (settings changed while the title runs)", f.rva);
            true
        }
        Err(e) => {
            tracing::warn!("settings: frame_settings_mgr_needs_update at title+{:#x} not placed: {e}; every change waits for the next start", f.rva);
            false
        }
    };
    #[cfg(feature = "diagnostics")]
    {
        let f = &m.update;
        // SAFETY: as above.
        match unsafe {
            larp_loader::detour(base + f.rva, f.entry, f.rip_relative, settings_updated as *const () as usize, &SETTINGS_UPDATE)
        } {
            Ok(()) => tracing::debug!("hook: frame_settings_mgr_update at title+{:#x} (counted)", f.rva),
            Err(e) => tracing::debug!("settings: frame_settings_mgr_update at title+{:#x} not placed: {e}; its calls are not counted", f.rva),
        }
    }
    larp_hle::settings::hooked(m, live);
}

/// Holds the title's world LOD scale at the value the layer's `lod_scale`
/// option asked for, in the image at `base`, if it is a build we have them
/// for (`larp_game::hooks::LodScale`). The title's LOD start-up stores 1.0
/// into it (+0x1df504d) and a subsystem init stores 0.0 (+0x5c7c855), and
/// its per-frame consumer divides by it, so either would leave the setting
/// ignored (or the distances infinite) for the rest of the session. The
/// check runs inside the settings manager update's condition, which the
/// title asks every frame in the world; when that is not hooked, a thread
/// every half second instead. The metres global beside it (+0x6b520b0) is
/// only written by the title's own settings apply and never clobbered, so
/// the hold never writes it. Call before the title runs, after
/// `settings`.
pub fn lod_scale(blake3_hex: &str, base: usize) {
    const WITHOUT: &str = "the title's LOD start-up wins after it runs";
    let Some(r) = larp_game::hooks::hooks(blake3_hex).and_then(|h| h.lod_scale.as_ref()) else {
        tracing::warn!("hook: none for this build (lod scale hold): {WITHOUT}");
        return;
    };
    larp_hle::settings::lod_scale_at(base + r.scale);
    if larp_hle::settings::live() {
        return;
    }
    tracing::info!(
        "settings: the update's condition is not watched: object detail distance held by a thread"
    );
    let started = std::thread::Builder::new().name("larp-lod".to_owned()).spawn(|| loop {
        larp_hle::settings::lod_scale_once();
        std::thread::sleep(std::time::Duration::from_millis(500));
    });
    if let Err(error) = started {
        tracing::warn!(
            "settings: object detail distance is not held, its thread did not start: {error}"
        );
    }
}

#[cfg(test)]
mod lod_scale_tests {
    use super::RETAIL_BUILD;

    /// The two globals are where T0's sweep found every write and read of
    /// them: the scale the LOD start-up resets and the metres the apply
    /// makes of it.
    #[test]
    fn the_globals_are_where_the_title_keeps_them() {
        let r = larp_game::hooks::hooks(RETAIL_BUILD)
            .and_then(|h| h.lod_scale)
            .expect("the build's entry");
        assert_eq!(r.scale, 0x0a15_e200);
        assert_eq!(r.metres, 0x06b5_20b0);
    }
}

/// The title's camera selector as it was, the accessor of the object that
/// holds the view mode, and the mode's offset in it
/// (`larp_game::hooks::FirstPerson`).
static FIRST_PERSON_SELECT: AtomicUsize = AtomicUsize::new(0);
static FIRST_PERSON_STATE: AtomicUsize = AtomicUsize::new(0);
static FIRST_PERSON_MODE_AT: AtomicUsize = AtomicUsize::new(0);

/// At the entry of the title's camera selector, on its camera thread: the
/// view mode is held at first person or given back
/// (`larp_hle::firstperson`).
extern "C" fn first_person_selecting() {
    // SAFETY: the title's own accessor, which takes no arguments, called on the camera thread
    // as the title calls it.
    let state = unsafe { std::mem::transmute::<usize, extern "C" fn() -> usize>(FIRST_PERSON_STATE.load(Ordering::Acquire)) }();
    if state != 0 {
        // SAFETY: the live object whose view mode the title's own test reads.
        unsafe { larp_hle::firstperson::selecting((state + FIRST_PERSON_MODE_AT.load(Ordering::Acquire)) as *mut u32) };
    }
}

/// In place of the camera selector, whose arguments are not known: the
/// flags and every register a caller may pass something in are kept over
/// [`first_person_selecting`] (called with its shadow space, the stack on
/// 16 bytes), then the selector as it was runs with them.
#[unsafe(naked)]
extern "C" fn first_person_select() {
    core::arch::naked_asm!(
        "pushfq",
        "push rax",
        "push rcx",
        "push rdx",
        "push r8",
        "push r9",
        "push r10",
        "push r11",
        "sub rsp, 0x88",
        "movups [rsp + 0x20], xmm0",
        "movups [rsp + 0x30], xmm1",
        "movups [rsp + 0x40], xmm2",
        "movups [rsp + 0x50], xmm3",
        "movups [rsp + 0x60], xmm4",
        "movups [rsp + 0x70], xmm5",
        "call {selecting}",
        "movups xmm0, [rsp + 0x20]",
        "movups xmm1, [rsp + 0x30]",
        "movups xmm2, [rsp + 0x40]",
        "movups xmm3, [rsp + 0x50]",
        "movups xmm4, [rsp + 0x60]",
        "movups xmm5, [rsp + 0x70]",
        "add rsp, 0x88",
        "pop r11",
        "pop r10",
        "pop r9",
        "pop r8",
        "pop rdx",
        "pop rcx",
        "pop rax",
        "popfq",
        "jmp qword ptr [rip + {original}]",
        selecting = sym first_person_selecting,
        original = sym FIRST_PERSON_SELECT,
    )
}

/// Detours the title's camera selector in the image at `base`, if it is a
/// build we have it for: the `first_person` option (the settings file, the
/// menu's row, F7) then switches the title's first-person view. Call
/// before the title runs.
pub fn first_person(blake3_hex: &str, base: usize) {
    let Some(p) = larp_game::hooks::hooks(blake3_hex).and_then(|h| h.first_person.as_ref()) else {
        tracing::warn!("hook: none for this build (camera selector): the first-person option does nothing");
        return;
    };
    FIRST_PERSON_STATE.store(base + p.view_state, Ordering::Release);
    FIRST_PERSON_MODE_AT.store(p.view_mode_at, Ordering::Release);
    let f = &p.select;
    // SAFETY: the table is for this exact image (its hash), mapped at `base`, and no title
    // code runs yet; the hook keeps the selector's registers and stack.
    match unsafe {
        larp_loader::detour(base + f.rva, f.entry, f.rip_relative, first_person_select as *const () as usize, &FIRST_PERSON_SELECT)
    } {
        Ok(()) => tracing::debug!("hook: the camera selector at title+{:#x} (first-person view, F7 or the menu)", f.rva),
        Err(e) => tracing::warn!("hook: the camera selector at title+{:#x} not placed: {e}; the first-person option does nothing", f.rva),
    }
}

fn turn_limit_enabled(value: Option<&std::ffi::OsStr>) -> bool {
    value.is_some_and(|v| v == "1")
}

#[cfg(test)]
#[test]
fn fast_turn_is_the_default_and_the_limiter_can_be_restored() {
    use std::ffi::OsStr;

    assert!(!turn_limit_enabled(None));
    assert!(!turn_limit_enabled(Some(OsStr::new("0"))));
    assert!(!turn_limit_enabled(Some(OsStr::new("off"))));
    assert!(turn_limit_enabled(Some(OsStr::new("1"))));
}

/// From SAS CNF LARP LAUNCHER 1.4.2 (#3362, SASKOMANDO 3c3ed03):
/// takes out the title's limit on the camera's turn between two frames,
/// which made the motion vectors of fast turns far too short
/// (`larp_game::hooks::Hooks::turn_limit`; `LARP_TURN_LIMIT=1` leaves it).
/// Call before the title runs.
pub fn turn_limit(blake3_hex: &str, base: usize) {
    let Some(l) = larp_game::hooks::hooks(blake3_hex).and_then(|h| h.turn_limit) else {
        tracing::warn!("hook: none for this build (turn limit): the motion vectors of fast turns stay short");
        return;
    };
    if turn_limit_enabled(std::env::var_os("LARP_TURN_LIMIT").as_deref()) {
        tracing::info!("hook: the title's limit on the camera's turn between frames is left (LARP_TURN_LIMIT)");
        return;
    }
    // SAFETY: the table is for this exact image (its hash), mapped at `base`, and no title
    // code runs yet; the bytes are checked before they are changed.
    match unsafe { larp_loader::patch(base + l.rva, l.old, l.new) } {
        Ok(()) => tracing::info!("hook: motion vectors follow the camera through fast turns (title+{:#x})", l.rva),
        Err(e) => tracing::warn!("hook: the turn limit at title+{:#x} not patched: {e}; the motion vectors of fast turns stay short", l.rva),
    }
}

static FSR_INIT_ORIG: AtomicUsize = AtomicUsize::new(0);
static FSR_RESIZE_ORIG: AtomicUsize = AtomicUsize::new(0);
static FSR_DISPATCH_ORIG: AtomicUsize = AtomicUsize::new(0);
static FSR_IMAGE_BASE: AtomicUsize = AtomicUsize::new(0);
static FSR_FLAG_OFFSET: AtomicUsize = AtomicUsize::new(0x98);
static FSR_G_COLOR_RVA: AtomicUsize = AtomicUsize::new(0);
static FSR_G_DEPTH_RVA: AtomicUsize = AtomicUsize::new(0);
static FSR_MASK_OFFSETS: [AtomicUsize; 5] = [
    AtomicUsize::new(0xB0),
    AtomicUsize::new(0xB8),
    AtomicUsize::new(0xC8),
    AtomicUsize::new(0xD0),
    AtomicUsize::new(0xE8),
];
static FSR_MASKS_SAID: AtomicUsize = AtomicUsize::new(0);

unsafe fn fsr_masks_allocated(this: usize) -> bool {
    if this == 0 {
        return false;
    }
    for off in &FSR_MASK_OFFSETS {
        let p = unsafe { *((this + off.load(Ordering::Relaxed)) as *const usize) };
        if p == 0 {
            return false;
        }
    }
    true
}

unsafe fn fsr_dispatch_inputs_ready(this: usize, params: *const usize) -> bool {
    if this == 0 || params.is_null() {
        return false;
    }
    if !unsafe { fsr_masks_allocated(this) } {
        return false;
    }
    let p3_3 = unsafe { *params.add(3) };
    if p3_3 == 0 || unsafe { *((p3_3 + 0x28) as *const usize) } == 0 {
        return false;
    }
    let base = FSR_IMAGE_BASE.load(Ordering::Acquire);
    let g_depth = unsafe { *((base + FSR_G_DEPTH_RVA.load(Ordering::Relaxed)) as *const usize) };
    if g_depth == 0 || unsafe { *((g_depth + 8) as *const usize) } == 0 {
        return false;
    }
    let g_color = unsafe { *((base + FSR_G_COLOR_RVA.load(Ordering::Relaxed)) as *const usize) };
    if g_color == 0 {
        return false;
    }
    let c8 = unsafe { *((g_color + 8) as *const usize) };
    if c8 == 0 {
        return false;
    }
    let c28 = unsafe { *((c8 + 0x28) as *const usize) };
    c28 != 0 && unsafe { *((c28 + 8) as *const usize) } != 0
}

extern "system" fn fsr_reactive_init(this: usize) {
    let orig = FSR_INIT_ORIG.load(Ordering::Acquire);
    let flag_off = FSR_FLAG_OFFSET.load(Ordering::Relaxed);
    // SAFETY: `this` is the title's `FSRUpscaler` singleton; setting `this+0x98 = 1`
    // before `0x28EF1D0` calls `0x28F0710` allocates the reactive (`0xB0/0xB8`) and
    // T&C (`0xC8/0xD0`) R8_UNORM masks.
    unsafe {
        if this != 0 {
            *((this + flag_off) as *mut u8) = 1;
        }
        let f: extern "system" fn(usize) = std::mem::transmute(orig);
        f(this);
        if this != 0 && !fsr_masks_allocated(this) {
            *((this + flag_off) as *mut u8) = 0;
            tracing::warn!("hook: FSR reactive masks allocation incomplete after Init; leaving this+0x98=0");
        } else if this != 0 {
            tracing::info!("hook: FSR reactive & T&C masks allocated cleanly (this+0x98=1, LARP_DLSS_REACTIVE_WATER=1)");
        }
    }
}

extern "system" fn fsr_reactive_resize(this: usize) {
    let orig = FSR_RESIZE_ORIG.load(Ordering::Acquire);
    let flag_off = FSR_FLAG_OFFSET.load(Ordering::Relaxed);
    unsafe {
        if this != 0 {
            *((this + flag_off) as *mut u8) = 1;
        }
        let f: extern "system" fn(usize) = std::mem::transmute(orig);
        f(this);
        if this != 0 && !fsr_masks_allocated(this) {
            *((this + flag_off) as *mut u8) = 0;
            tracing::warn!("hook: FSR reactive masks incomplete after Resize; disabling this+0x98");
        }
    }
}

extern "system" fn fsr_reactive_dispatch(this: usize, out: *mut u8, params: *const usize) -> *mut u8 {
    let orig = FSR_DISPATCH_ORIG.load(Ordering::Acquire);
    let flag_off = FSR_FLAG_OFFSET.load(Ordering::Relaxed);
    unsafe {
        let ready = fsr_dispatch_inputs_ready(this, params);
        if this != 0 {
            *((this + flag_off) as *mut u8) = u8::from(ready);
        }
        if !ready && FSR_MASKS_SAID.fetch_add(1, Ordering::Relaxed) < 4 {
            tracing::debug!("hook: FSRCreateMasks skipped for one frame (input resource not ready)");
        }
        let f: extern "system" fn(usize, *mut u8, *const usize) -> *mut u8 = std::mem::transmute(orig);
        f(this, out, params)
    }
}

/// `LARP_DLSS_REACTIVE_WATER=1` (default on): detours `FSRUpscaler`
/// Init/Resize/Dispatch to safely set `this+0x98 = 1` with per-frame input
/// null checks so the title runs `FSRCreateMasks` and supplies the R8_UNORM
/// reactive (`0xD8`) and T&C (`0x108`) masks to DLSS. Call before the title runs.
pub fn dlss_reactive_water(blake3_hex: &str, base: usize) {
    let enabled = larp_core::opts::reactive_water_enabled(std::env::var("LARP_DLSS_REACTIVE_WATER").ok().as_deref());
    if !enabled {
        return;
    }
    let Some(m) = larp_game::hooks::hooks(blake3_hex).and_then(|h| h.fsr_reactive_masks.as_ref()) else {
        tracing::warn!("hook: none for this build (LARP_DLSS_REACTIVE_WATER=1)");
        return;
    };
    FSR_IMAGE_BASE.store(base, Ordering::Release);
    FSR_FLAG_OFFSET.store(m.flag_offset, Ordering::Release);
    FSR_G_COLOR_RVA.store(m.g_color_rva, Ordering::Release);
    FSR_G_DEPTH_RVA.store(m.g_depth_rva, Ordering::Release);
    for (dst, &off) in FSR_MASK_OFFSETS.iter().zip(&m.mask_offsets) {
        dst.store(off, Ordering::Release);
    }
    // SAFETY: exact verified 1.0.2.1 prologues with zero RIP-relative ops, before title runs.
    let init_ok = unsafe {
        larp_loader::detour(
            base + m.init.rva,
            m.init.entry,
            m.init.rip_relative,
            fsr_reactive_init as *const () as usize,
            &FSR_INIT_ORIG,
        )
    };
    let resize_ok = unsafe {
        larp_loader::detour(
            base + m.resize.rva,
            m.resize.entry,
            m.resize.rip_relative,
            fsr_reactive_resize as *const () as usize,
            &FSR_RESIZE_ORIG,
        )
    };
    let dispatch_ok = unsafe {
        larp_loader::detour(
            base + m.dispatch.rva,
            m.dispatch.entry,
            m.dispatch.rip_relative,
            fsr_reactive_dispatch as *const () as usize,
            &FSR_DISPATCH_ORIG,
        )
    };
    match (init_ok, resize_ok, dispatch_ok) {
        (Ok(()), Ok(()), Ok(())) => tracing::info!(
            "hook: LARP_DLSS_REACTIVE_WATER=1 armed (init={:#x}, resize={:#x}, dispatch={:#x}, flag=+{:#x})",
            m.init.rva,
            m.resize.rva,
            m.dispatch.rva,
            m.flag_offset
        ),
        (i, r, d) => tracing::warn!(
            ?i,
            ?r,
            ?d,
            "hook: LARP_DLSS_REACTIVE_WATER=1 partial detour failure; reactive water mask may stay inactive"
        ),
    }
}

/// Mip streaming's decisions as they were, for the diagnostics counts
/// (`larp_gpu::texevents::mips`): add entry, eligible, lower caps,
/// records' expiry, handle release, record init, owner band (the swap-in's
/// count is taken by its replacement, `crate::mips`).
#[cfg(feature = "diagnostics")]
static MIP_COUNTS: [AtomicUsize; 7] = [const { AtomicUsize::new(0) }; 7];

/// # Safety
/// Slot `i` of [`MIP_COUNTS`] holds the function as it was, of type `F`.
#[cfg(feature = "diagnostics")]
unsafe fn mip_original<F: Copy>(i: usize) -> F {
    let at = MIP_COUNTS[i].load(Ordering::Acquire);
    // SAFETY: by the contract, a function pointer of type `F`.
    unsafe { std::mem::transmute_copy(&at) }
}

/// In place of `tex_mip_job_add_entry_q(job, texinfo, target, prio)`:
/// four register arguments, nothing read above its return address; `rax`
/// (0 added, 1 the job's pages, 2 its ring) passed back.
#[cfg(feature = "diagnostics")]
extern "system" fn mip_add_entry(job: u64, texinfo: u64, target: u64, prio: u64) -> u64 {
    use larp_hle::texevents::mips;
    // SAFETY: the function as it was (`mip_counts`).
    let original: extern "system" fn(u64, u64, u64, u64) -> u64 = unsafe { mip_original(0) };
    let queued = mips::queued(texinfo as usize);
    let outcome = original(job, texinfo, target, prio);
    mips::asked(texinfo as usize, target as u8, queued, outcome as u32);
    outcome
}

/// In place of `tex_mip_request_eligible_q(class, slot, job, target,
/// force)`: the fifth argument is on the stack and is passed on there;
/// the result is al.
#[cfg(feature = "diagnostics")]
extern "system" fn mip_eligible(class: u64, slot: u64, job: u64, target: u64, force: u64) -> u64 {
    // SAFETY: the function as it was (`mip_counts`).
    let original: extern "system" fn(u64, u64, u64, u64, u64) -> u64 = unsafe { mip_original(1) };
    let result = original(class, slot, job, target, force);
    larp_hle::texevents::mips::eligible(
        class as u32,
        slot as u16,
        job as usize,
        target as u8,
        force as u8 != 0,
        result as u8 != 0,
    );
    result
}

/// In place of `tex_stream_budget_lower_caps(&saved, shortfall, lo, hi)`.
#[cfg(feature = "diagnostics")]
extern "system" fn mip_lower_caps(saved: u64, shortfall: u64, lo: u64, hi: u64) -> u64 {
    // SAFETY: the function as it was (`mip_counts`).
    let original: extern "system" fn(u64, u64, u64, u64) -> u64 = unsafe { mip_original(2) };
    let read = || {
        if saved == 0 {
            return 0;
        }
        // SAFETY: the title's i64 the function adds to, alive through its call.
        unsafe { (saved as *const i64).read_unaligned() }
    };
    let before = read();
    let result = original(saved, shortfall, lo, hi);
    larp_hle::texevents::mips::lowered(shortfall as i64, read().wrapping_sub(before));
    result
}

/// In place of `tex_stream_records_expire_q(map)`: the thread marked while
/// it runs.
#[cfg(feature = "diagnostics")]
extern "system" fn mip_expire(map: u64) -> u64 {
    // SAFETY: the function as it was (`mip_counts`).
    let original: extern "system" fn(u64) -> u64 = unsafe { mip_original(3) };
    larp_hle::texevents::mips::expiring(true);
    let result = original(map);
    larp_hle::texevents::mips::expiring(false);
    result
}

/// In place of `tex_stream_handle_release(&handle)`: a live handle counted
/// before the call (which clears it).
#[cfg(feature = "diagnostics")]
extern "system" fn mip_release(handle: u64) -> u64 {
    // SAFETY: the function as it was (`mip_counts`).
    let original: extern "system" fn(u64) -> u64 = unsafe { mip_original(4) };
    // SAFETY: the title's handle dword, alive through its own call.
    if handle != 0 && unsafe { (handle as *const u32).read_unaligned() } & 0x1FFF_FFFF != 0 {
        larp_hle::texevents::mips::released();
    }
    original(handle)
}

/// In place of `tex_stream_record_init_q`: seven arguments, the last three
/// on the stack (the sixth a float, passed on by its bits).
#[cfg(feature = "diagnostics")]
extern "system" fn mip_record_init(a: u64, b: u64, c: u64, d: u64, e: u64, f: u64, g: u64) -> u64 {
    // SAFETY: the function as it was (`mip_counts`).
    let original: extern "system" fn(u64, u64, u64, u64, u64, u64, u64) -> u64 = unsafe { mip_original(5) };
    larp_hle::texevents::mips::record_made();
    original(a, b, c, d, e, f, g)
}

/// In place of `tex_stream_owner_set_band(owner, band)`: the owner's band
/// (+13 bits 4-6) read before the call.
#[cfg(feature = "diagnostics")]
extern "system" fn mip_set_band(owner: u64, band: u64) -> u64 {
    // SAFETY: the function as it was (`mip_counts`).
    let original: extern "system" fn(u64, u64) -> u64 = unsafe { mip_original(6) };
    // SAFETY: the title's owner, alive through its own call.
    let old = if owner != 0 { (unsafe { (owner as *const u8).add(13).read() } >> 4) & 7 } else { 4 };
    larp_hle::texevents::mips::band_set(old, band as u8);
    original(owner, band)
}

/// Diagnostics builds: detours mip streaming's decisions and the stream
/// records' life in the image at `base`, if it is a build we have them
/// for, for the counts that follow each mip slot and the stream memory's
/// state (`larp_gpu::texevents::mips`). Call before the title runs.
#[cfg(feature = "diagnostics")]
pub fn mip_counts(blake3_hex: &str, base: usize) {
    let Some(m) = larp_game::hooks::hooks(blake3_hex).and_then(|h| h.mip_counts) else {
        tracing::debug!("hook: none for this build (mip counts): mip slots are not followed");
        return;
    };
    larp_hle::texevents::mips::hooked(larp_hle::texevents::mips::Globals {
        slots: base + m.slots,
        classes: base + m.classes,
        limits: base + m.limits,
        starved: base + m.starved,
        pressure: base + m.pressure,
        reserve: base + m.reserve,
        used: base + m.used,
        budget: base + m.budget,
        step: base + m.step,
        view: base + m.view,
        scales: base + m.scales,
        mip_bias: base + m.mip_bias,
        motion: base + m.motion,
    });
    let detours: [(&str, &larp_game::hooks::Function, usize); 7] = [
        ("tex_mip_job_add_entry_q", &m.add_entry, mip_add_entry as *const () as usize),
        ("tex_mip_request_eligible_q", &m.eligible, mip_eligible as *const () as usize),
        ("tex_stream_budget_lower_caps", &m.lower_caps, mip_lower_caps as *const () as usize),
        ("tex_stream_records_expire_q", &m.expire, mip_expire as *const () as usize),
        ("tex_stream_handle_release", &m.release, mip_release as *const () as usize),
        ("tex_stream_record_init_q", &m.record_init, mip_record_init as *const () as usize),
        ("tex_stream_owner_set_band", &m.set_band, mip_set_band as *const () as usize),
    ];
    for (i, (name, f, hook)) in detours.into_iter().enumerate() {
        // SAFETY: the table is for this exact image (its hash), mapped at
        // `base`, and no title code runs yet.
        match unsafe { larp_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, &MIP_COUNTS[i]) } {
            Ok(()) => tracing::debug!("hook: {name} at title+{:#x} (mip counts)", f.rva),
            Err(e) => tracing::debug!("hook: {name} at title+{:#x} not placed: {e} (mip counts)", f.rva),
        }
    }
}

/// `tex_bink_writeback_frame_planes` as it was, and where its player's
/// fields are (`larp_game::hooks::VideoPlanes`).
static WRITEBACK: AtomicUsize = AtomicUsize::new(0);
static VIDEO_FIELDS: [AtomicUsize; 9] = [const { AtomicUsize::new(0) }; 9];

/// In place of `tex_bink_writeback_frame_planes(player)`: the function
/// itself (it only writes cache lines back), then, as it decides, the
/// present planes of the set just decoded are told to the texture events
/// (`larp_gpu::texevents::video_written`) with their window-A pointers,
/// or why it did nothing. Wrapped: one argument in rcx, nothing read above
/// its return address; the other argument registers are passed on as they
/// come and `rax` is passed back.
extern "system" fn planes_written_back(player: u64, b: u64, c: u64, d: u64) -> u64 {
    use larp_hle::texevents::VideoSkip;
    // SAFETY: the function as it was.
    let original: extern "system" fn(u64, u64, u64, u64) -> u64 =
        unsafe { std::mem::transmute(WRITEBACK.load(Ordering::Acquire)) };
    let result = original(player, b, c, d);
    let field = |i: usize| VIDEO_FIELDS[i].load(Ordering::Relaxed);
    let [no_textures_at, state_at, playing, set_at, sets_at, set_stride, plane_stride, sets, planes] =
        std::array::from_fn(field);
    let p = player as *const u8;
    if p.is_null() {
        return result;
    }
    // SAFETY: the player the title passed, alive through its own call; the
    // offsets are the build's (`VideoPlanes`).
    let (no_textures, state) = unsafe { (p.add(no_textures_at).read(), p.add(state_at).read()) };
    if no_textures != 0 {
        larp_hle::texevents::video_skipped(VideoSkip::NoTextures);
        return result;
    }
    if usize::from(state) != playing {
        larp_hle::texevents::video_skipped(VideoSkip::NotPlaying);
        return result;
    }
    // SAFETY: as above.
    let set = unsafe { p.add(set_at).cast::<u32>().read_unaligned() };
    if set as usize >= sets {
        larp_hle::texevents::video_skipped(VideoSkip::SetIndex);
        return result;
    }
    let mut present = Vec::with_capacity(planes);
    for plane in 0..planes {
        // SAFETY: as above: the set's planes, 16 bytes each.
        let (buffer, allocate) = unsafe {
            let at = p.add(sets_at + set_stride * set as usize + plane_stride * plane);
            (at.cast::<u64>().read_unaligned(), at.add(8).cast::<u32>().read_unaligned())
        };
        if allocate != 0 && buffer != 0 {
            present.push((plane as u32, buffer as usize));
        }
    }
    larp_hle::texevents::video_written(pager_windows(), player as usize, set, &present);
    result
}

/// Detours the video player's write-back of a decoded frame's planes in
/// the image at `base`, if it is a build we have it for and the pager's
/// windows are known (`streamed_final` placed its detours: the plane
/// pointers are window-A addresses): each plane of the set just decoded
/// goes up whole into the host textures at its window-B address
/// (`larp_gpu::texevents`). Call after `streamed_final`, before the
/// title runs.
pub fn video_planes(blake3_hex: &str, base: usize) {
    let Some(v) = larp_game::hooks::hooks(blake3_hex).and_then(|h| h.video_planes) else {
        tracing::warn!("hook: none for this build (video planes): video planes get no statement of their write-back (texture events)");
        return;
    };
    if WINDOW_GLOBALS[0].load(Ordering::Relaxed) == 0 {
        tracing::warn!(
            "hook: tex_bink_writeback_frame_planes not placed: the pager's windows are not known; video \
             planes get no statement of their write-back (texture events)"
        );
        return;
    }
    let fields = [
        v.no_textures_at,
        v.state_at,
        usize::from(v.playing),
        v.set_at,
        v.sets_at,
        v.set_stride,
        v.plane_stride,
        v.sets as usize,
        v.planes as usize,
    ];
    for (slot, value) in VIDEO_FIELDS.iter().zip(fields) {
        slot.store(value, Ordering::Relaxed);
    }
    let f = &v.writeback;
    // SAFETY: the table is for this exact image (its hash), mapped at
    // `base`, and no title code runs yet.
    match unsafe {
        larp_loader::detour(base + f.rva, f.entry, f.rip_relative, planes_written_back as *const () as usize, &WRITEBACK)
    } {
        Ok(()) => tracing::debug!("hook: tex_bink_writeback_frame_planes at title+{:#x} (texture events)", f.rva),
        Err(e) => tracing::warn!(
            "hook: tex_bink_writeback_frame_planes at title+{:#x} not placed: {e}; video planes get no \
             statement of their write-back (texture events)",
            f.rva
        ),
    }
}

/// TEMPORARY (phone audio): `aud_speech_line_play_q` and the two speech
/// prepares as they were.
#[cfg(feature = "diagnostics")]
static LINE_PLAY: AtomicUsize = AtomicUsize::new(0);
#[cfg(feature = "diagnostics")]
static PREPARE_SOUND: AtomicUsize = AtomicUsize::new(0);
#[cfg(feature = "diagnostics")]
static PREPARE_WITH_DSP: AtomicUsize = AtomicUsize::new(0);

/// A title string of at most 96 bytes, or `-` for a null pointer.
#[cfg(feature = "diagnostics")]
fn title_str(at: usize) -> String {
    if at == 0 {
        return "-".into();
    }
    // SAFETY: a string the title reads in the same function.
    let bytes = (0..96).map(|i| unsafe { ((at + i) as *const u8).read() }).take_while(|&b| b != 0);
    String::from_utf8_lossy(&bytes.collect::<Vec<_>>()).into_owned()
}

/// In place of `aud_speech_line_play_q(line, params)`: the function, and a
/// line naming the line, its volume type and route, the player index the
/// route set, the result and the speech sound and owner it made, which the
/// prepare lines name.
#[cfg(feature = "diagnostics")]
extern "system" fn speech_line_play(line: usize, params: usize) -> u64 {
    // SAFETY: the function as it was.
    let original: extern "system" fn(usize, usize) -> u64 = unsafe { std::mem::transmute(LINE_PLAY.load(Ordering::Acquire)) };
    // SAFETY: the title's line and its sound parameters, which the function reads.
    let ((context, other, kind), route, player) = unsafe {
        let desc = ((line + 48) as *const usize).read();
        let names = if desc == 0 {
            ("-".to_string(), "-".to_string(), u32::MAX)
        } else {
            (
                title_str((desc as *const usize).read()),
                title_str(((desc + 8) as *const usize).read()),
                ((desc + 16) as *const u32).read(),
            )
        };
        (names, ((params + 96) as *const u32).read(), ((params + 404) as *const u8).read())
    };
    let result = original(line, params);
    // SAFETY: as above; the sound the function stored, live unless its state is 6.
    let (sound, owner) = unsafe {
        let sound = ((line + 24) as *const usize).read();
        let live = sound != 0 && ((sound + 532) as *const u32).read() != 6;
        (sound, if live { ((sound + 456) as *const usize).read() } else { 0 })
    };
    tracing::debug!(
        %context,
        %other,
        volume_type = kind,
        route = format_args!("{route:#010x}"),
        player,
        played = result as u8,
        sound = format_args!("{sound:#x}"),
        owner = format_args!("{owner:#x}"),
        "speech line"
    );
    result
}

/// The last result each speech owner's prepare gave, by function.
#[cfg(feature = "diagnostics")]
fn speech_prepared(which: &'static str, owner: usize, slot: usize, result: u32) {
    static LAST: std::sync::Mutex<Option<std::collections::HashMap<(&'static str, usize), u32>>> = std::sync::Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let before = last.get_or_insert_with(Default::default).insert((which, owner), result);
    if before != Some(result) {
        tracing::debug!(
            owner = format_args!("{owner:#x}"),
            slot = format_args!("{slot:#x}"),
            before = ?before,
            result,
            "speech {which}: result changed (0 ready, 1 pending, 2 failed)"
        );
    }
}

#[cfg(feature = "diagnostics")]
extern "system" fn speech_prepare_sound(owner: usize, slot: usize, a3: usize) -> u64 {
    // SAFETY: the function as it was.
    let original: extern "system" fn(usize, usize, usize) -> u64 = unsafe { std::mem::transmute(PREPARE_SOUND.load(Ordering::Acquire)) };
    let result = original(owner, slot, a3);
    speech_prepared("prepare", owner, slot, result as u32);
    result
}

#[cfg(feature = "diagnostics")]
extern "system" fn speech_prepare_with_dsp(owner: usize, slot: usize, a3: usize) -> u64 {
    // SAFETY: the function as it was.
    let original: extern "system" fn(usize, usize, usize) -> u64 = unsafe { std::mem::transmute(PREPARE_WITH_DSP.load(Ordering::Acquire)) };
    let result = original(owner, slot, a3);
    speech_prepared("prepare with DSP presets", owner, slot, result as u32);
    result
}

/// TEMPORARY (phone audio): detours the title's speech line play and its
/// speech prepares, in a diagnostics build, to log what each line does.
/// Call before the title runs.
#[cfg(feature = "diagnostics")]
pub fn speech(blake3_hex: &str, base: usize) {
    let Some(s) = larp_game::hooks::hooks(blake3_hex).and_then(|h| h.speech) else {
        tracing::warn!("hook: none for this build (speech): no speech lines are logged");
        return;
    };
    let hooks: [(&str, larp_game::hooks::Function, usize, &AtomicUsize); 3] = [
        ("aud_speech_line_play_q", s.line_play, speech_line_play as *const () as usize, &LINE_PLAY),
        ("aud_speech_prepare_sound_q", s.prepare_sound, speech_prepare_sound as *const () as usize, &PREPARE_SOUND),
        ("aud_speech_prepare_with_dsp_q", s.prepare_with_dsp, speech_prepare_with_dsp as *const () as usize, &PREPARE_WITH_DSP),
    ];
    for (name, f, hook, original) in hooks {
        // SAFETY: the table is for this exact image (its hash), mapped at
        // `base`, and no title code runs yet.
        match unsafe { larp_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, original) } {
            Ok(()) => tracing::debug!("hook: {name} at title+{:#x} (speech lines)", f.rva),
            Err(e) => tracing::warn!("hook: {name} at title+{:#x} not placed: {e} (speech lines)", f.rva),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::map_upscaler_mode;

    #[test]
    fn map_upscaler_mode_handles_series_s_fallback_and_pc_upscaler() {
        // Without a PC upscaler answering, Series S native mode 7 falls back to TAA2 (6).
        assert_eq!(map_upscaler_mode(7, 0x40, false), 6);
        assert_eq!(map_upscaler_mode(7, 0x00, false), 6);
        assert_eq!(map_upscaler_mode(6, 0x40, false), 6);

        // With a ready PC upscaler answering, mode 6 with cap bit 0x40 maps to 7,
        // mode 6 without cap bit stays 6, and native mode 7 stays 7.
        assert_eq!(map_upscaler_mode(6, 0x40, true), 7);
        assert_eq!(map_upscaler_mode(6, 0x00, true), 6);
        assert_eq!(map_upscaler_mode(7, 0x40, true), 7);

        // Unrelated modes remain unchanged in both directions.
        for mode in [0, 1, 5, 8] {
            assert_eq!(map_upscaler_mode(mode, 0x40, false), mode);
            assert_eq!(map_upscaler_mode(mode, 0x40, true), mode);
        }
    }
}

#[cfg(test)]
mod global_table_shard_tests {
    use super::*;
    use std::sync::{
        Arc, Barrier,
        atomic::{AtomicBool, AtomicU8, AtomicU32},
    };

    static TEST_SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());
    static TEST_WRITTEN: [AtomicU8; 64] = [const { AtomicU8::new(0) }; 64];
    static TEST_REWRITES: [AtomicU32; 64] = [const { AtomicU32::new(0) }; 64];
    static TEST_ACTIVE_WRITERS: [AtomicU32; 64] = [const { AtomicU32::new(0) }; 64];
    static TEST_BINDS: [AtomicU32; 64] = [const { AtomicU32::new(0) }; 64];
    static LIVE_MODE_FLIP: AtomicBool = AtomicBool::new(false);

    extern "system" fn mock_global_bind(context: u64, block: u64) -> u64 {
        let idx = (block as usize) & 63;
        if TEST_WRITTEN[idx].load(Ordering::Acquire) & 1 == 0 {
            let concurrent = TEST_ACTIVE_WRITERS[idx].fetch_add(1, Ordering::SeqCst);
            assert_eq!(concurrent, 0, "two threads concurrently entered rewrite for block {idx}");
            let nested = ((context >> 32) & 0xFFFF) as u32;
            if nested != 0 {
                let nested_block = (nested - 1) as u64;
                let nested_mode = LIVE_MODE_FLIP.load(Ordering::Relaxed);
                let _ = global_table_bound_with_mode(
                    nested_mode,
                    nested_block as usize,
                    0,
                    nested_block,
                    mock_global_bind,
                );
            }
            TEST_REWRITES[idx].fetch_add(1, Ordering::AcqRel);
            std::thread::yield_now();
            TEST_WRITTEN[idx].store(1, Ordering::Release);
            TEST_ACTIVE_WRITERS[idx].fetch_sub(1, Ordering::SeqCst);
        }
        TEST_BINDS[idx].fetch_add(1, Ordering::AcqRel);
        context.wrapping_add(block)
    }

    #[test]
    fn sharded_global_table_rewrites_once_per_block_and_handles_nested_binds() {
        let _guard = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        for i in 0..64 {
            TEST_WRITTEN[i].store(0, Ordering::SeqCst);
            TEST_REWRITES[i].store(0, Ordering::SeqCst);
            TEST_ACTIVE_WRITERS[i].store(0, Ordering::SeqCst);
            TEST_BINDS[i].store(0, Ordering::SeqCst);
        }
        LIVE_MODE_FLIP.store(true, Ordering::SeqCst);
        GLOBAL_TABLE_WRITTEN[0].store(TEST_WRITTEN.as_ptr() as usize, Ordering::SeqCst);
        GLOBAL_TABLE_WRITTEN[1].store(62, Ordering::SeqCst);

        let barrier = Arc::new(Barrier::new(16));
        std::thread::scope(|scope| {
            for tid in 0..16u64 {
                let barrier = Arc::clone(&barrier);
                scope.spawn(move || {
                    barrier.wait();
                    let ctx_nested = (2u64 + 1) << 32 | tid;
                    let r = global_table_bound_with_mode(true, 7, ctx_nested, 7, mock_global_bind);
                    assert_eq!(r, ctx_nested.wrapping_add(7));
                    for step in 0..62u64 {
                        let b = (tid * 7 + step) % 62;
                        let r2 = global_table_bound_with_mode(true, b as usize, tid, b, mock_global_bind);
                        assert_eq!(r2, tid.wrapping_add(b));
                    }
                });
            }
        });

        for b in 0..62 {
            assert_eq!(TEST_REWRITES[b].load(Ordering::SeqCst), 1, "block {b}");
            let expected_binds = if b == 7 { 32 } else if b == 2 { 17 } else { 16 };
            assert_eq!(TEST_BINDS[b].load(Ordering::SeqCst), expected_binds, "bind count on {b}");
        }
        assert_eq!(HELD_GLOBAL_SHARDS.with(|m| m.get()), 0);
        assert!(!GLOBAL_TABLE_INSIDE.get());
    }

    #[test]
    fn unsharded_global_table_rewrites_once_per_block_across_threads() {
        let _guard = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        for i in 0..64 {
            TEST_WRITTEN[i].store(0, Ordering::SeqCst);
            TEST_REWRITES[i].store(0, Ordering::SeqCst);
            TEST_ACTIVE_WRITERS[i].store(0, Ordering::SeqCst);
            TEST_BINDS[i].store(0, Ordering::SeqCst);
        }
        LIVE_MODE_FLIP.store(false, Ordering::SeqCst);
        GLOBAL_TABLE_WRITTEN[0].store(TEST_WRITTEN.as_ptr() as usize, Ordering::SeqCst);
        GLOBAL_TABLE_WRITTEN[1].store(16, Ordering::SeqCst);

        let barrier = Arc::new(Barrier::new(12));
        std::thread::scope(|scope| {
            for tid in 0..12u64 {
                let barrier = Arc::clone(&barrier);
                scope.spawn(move || {
                    barrier.wait();
                    let ctx_desc = (4u64 + 1) << 32 | tid;
                    let _ = global_table_bound_with_mode(false, 11, ctx_desc, 11, mock_global_bind);
                    for k in 0..16u64 {
                        let b = (tid * 3 + k) % 16;
                        let _ = global_table_bound_with_mode(false, b as usize, tid, b, mock_global_bind);
                    }
                    assert_eq!(HELD_GLOBAL_SHARDS.with(|m| m.get()), 0);
                    assert!(!GLOBAL_TABLE_INSIDE.get());
                });
            }
        });

        for b in 0..16 {
            assert_eq!(TEST_REWRITES[b].load(Ordering::SeqCst), 1, "block {b}");
        }
    }

    #[test]
    fn sharded_binds_count_engagement_and_unsharded_binds_do_not() {
        let _guard = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        for i in 0..64 {
            TEST_WRITTEN[i].store(0, Ordering::SeqCst);
            TEST_ACTIVE_WRITERS[i].store(0, Ordering::SeqCst);
        }
        GLOBAL_TABLE_WRITTEN[0].store(TEST_WRITTEN.as_ptr() as usize, Ordering::SeqCst);
        GLOBAL_TABLE_WRITTEN[1].store(62, Ordering::SeqCst);
        let binds = || larp_core::engage::snapshot()[larp_core::engage::Engage::LockShardGlobalBinds as usize];
        let before = binds();
        assert_eq!(global_table_bound_with_mode(false, 3, 1, 3, mock_global_bind), 4);
        assert_eq!(binds(), before);
        assert_eq!(global_table_bound_with_mode(true, 5, 1, 5, mock_global_bind), 6);
        assert_eq!(binds(), before + 1);
        assert_eq!(global_table_bound_with_mode(true, 5, 1, 5, mock_global_bind), 6);
        assert_eq!(binds(), before + 1);
    }
}

// ---------------------------------------------------------------------------
// Scarlett spinlock, MPMC job pop, and frameheap DIV-free hooks (`W5-TTAS-SPINFIX`)
// ---------------------------------------------------------------------------

const TTAS_SPINFIX_OPT: &str = "W5-TTAS-SPINFIX";
const CS_FREE_OWNER: u64 = 0xFFFF_FFFF_0000_0000;
const CS_TTAS_SPIN_CAP: u32 = 128;
const MPMC_RING_MASK: u32 = 0x7FF;
const MPMC_RING_STRIDE: u32 = 0x800;

struct SpinFixState {
    fixes: larp_game::hooks::SpinFixes,
    base: usize,
    tls_index: u32,
}

static SPIN_FIX_STATE: std::sync::OnceLock<SpinFixState> = std::sync::OnceLock::new();
static FRAMEHEAP_ALLOC_ORIG: AtomicUsize = AtomicUsize::new(0);

#[cfg(all(target_arch = "x86_64", target_os = "windows"))]
#[inline]
fn current_tls_array() -> usize {
    let array: usize;
    // SAFETY: reads ThreadLocalStoragePointer from Win64 TEB `gs:[0x58]`.
    unsafe { std::arch::asm!("mov {}, gs:[0x58]", out(reg) array, options(nostack, readonly)) };
    array
}

#[cfg(not(all(target_arch = "x86_64", target_os = "windows")))]
#[inline]
fn current_tls_array() -> usize {
    0
}

#[inline]
fn resolve_title_tid(state: &SpinFixState) -> u32 {
    // SAFETY: title `GetCurrentThreadId` IAT thunk at `base + get_current_tid`.
    let get_tid: extern "system" fn() -> u32 =
        unsafe { std::mem::transmute(state.base + state.fixes.get_current_tid) };
    let array = current_tls_array();
    if array != 0 {
        // SAFETY: `tls_index` is the OS-assigned static TLS slot of the mapped title image.
        let block = unsafe { *((array as *const usize).add(state.tls_index as usize)) };
        if block != 0 {
            // SAFETY: `tls_tid_at` (`0x1454`) is the title's cached `u32` thread ID field.
            let slot = (block + state.fixes.tls_tid_at) as *mut u32;
            let cached = unsafe { *slot };
            if cached != u32::MAX {
                return cached;
            }
            let tid = get_tid();
            unsafe { *slot = tid };
            return tid;
        }
    }
    get_tid()
}

/// Core TTAS recursive critical-section acquisition matching `0x4B40` semantics:
/// 1. Recursive owner fast path increments `recursion` at `+0x10`.
/// 2. Uncontended fast path acquires `CS_FREE_OWNER -> (tid << 32) | 1` immediately.
/// 3. Contended path spins in shared cache state (`Relaxed` load + `PAUSE` backoff,
///    capped at `min(spin_cap, 128)`) and attempts `LOCK CMPXCHG` only when `CS_FREE_OWNER`
///    is observed, eliminating cross-CCX RFO cache-line thrashing.
/// 4. On spin exhaustion, delegates to the title's slow waiter (`0xA7C330`).
#[inline]
fn acquire_critical_section_ttas(
    lock: usize,
    tid: u32,
    slow_wait: impl Fn(usize, u32, u64) -> u64,
) {
    // SAFETY: `lock` points to a 32-byte engine `sysCriticalSectionToken`:
    // `+0x00` `owner_and_waiters: AtomicU64`, `+0x10` `recursion: u32`, `+0x1C` `spin_cap: u32`.
    let owner_word = unsafe { &*(lock as *const std::sync::atomic::AtomicU64) };
    let recursion = (lock + 0x10) as *mut u32;
    let spin_cap = unsafe { *((lock + 0x1C) as *const u32) };

    let mut observed = owner_word.load(Ordering::Relaxed);
    if (observed >> 32) as u32 == tid {
        // SAFETY: current thread already holds this recursive critical section.
        unsafe { *recursion = (*recursion).wrapping_add(1) };
        return;
    }

    let desired = ((tid as u64) << 32) | 1;
    if observed == CS_FREE_OWNER {
        match owner_word.compare_exchange(
            CS_FREE_OWNER,
            desired,
            Ordering::Acquire,
            Ordering::Relaxed,
        ) {
            Ok(_) => {
                // SAFETY: lock just acquired by this thread.
                unsafe { *recursion = 1 };
                return;
            }
            Err(cur) => observed = cur,
        }
    }

    larp_core::engage::add(larp_core::engage::Engage::TtasLockSpins);
    let mut rem = spin_cap.min(CS_TTAS_SPIN_CAP);
    let mut backoff = 1u32;
    while rem > 0 {
        if observed == CS_FREE_OWNER {
            match owner_word.compare_exchange_weak(
                CS_FREE_OWNER,
                desired,
                Ordering::Acquire,
                Ordering::Relaxed,
            ) {
                Ok(_) => {
                    // SAFETY: lock just acquired by this thread.
                    unsafe { *recursion = 1 };
                    return;
                }
                Err(cur) => observed = cur,
            }
        } else {
            for _ in 0..backoff {
                std::hint::spin_loop();
            }
            if backoff < 4 {
                backoff <<= 1;
            }
            observed = owner_word.load(Ordering::Relaxed);
            rem -= 1;
        }
    }

    loop {
        while observed != CS_FREE_OWNER {
            let waited = slow_wait(lock, tid, observed);
            if (waited as u8) != 0 {
                // Slow waiter (`0xA7C330`) acquired ownership and initialized `recursion = 1`.
                return;
            }
            observed = owner_word.load(Ordering::Relaxed);
        }
        match owner_word.compare_exchange(
            CS_FREE_OWNER,
            desired,
            Ordering::Acquire,
            Ordering::Relaxed,
        ) {
            Ok(_) => {
                // SAFETY: lock just acquired by this thread.
                unsafe { *recursion = 1 };
                return;
            }
            Err(cur) => observed = cur,
        }
    }
}

extern "system" fn critical_lock_hook(lock: usize) {
    let Some(state) = SPIN_FIX_STATE.get() else { return };
    larp_core::engage::add(larp_core::engage::Engage::TtasLockCalls);
    let tid = resolve_title_tid(state);
    // SAFETY: title slow waiter `0xA7C330(lock, tid, observed) -> al`.
    let slow_wait: extern "system" fn(usize, u32, u64) -> u64 =
        unsafe { std::mem::transmute(state.base + state.fixes.critical_slow_wait) };
    acquire_critical_section_ttas(lock, tid, |l, t, obs| slow_wait(l, t, obs));
}

/// Bounded 2048-slot Vyukov MPMC queue pop matching `0x4D9DA60`, adding `PAUSE`
/// (`spin_loop`) on CAS-failure and sequence-ahead contention retries.
#[inline]
extern "system" fn mpmc_pop_hook(queue: usize) -> u64 {
    // SAFETY: `queue` layout verified at `0x4D9DA60`:
    // `+0x04`: `dequeue_pos: AtomicU32`, `+0x08`: `seqs: [AtomicU32; 2048]`,
    // `+0x2008`: `items: [u64; 2048]`.
    let dequeue_pos = unsafe { &*((queue + 0x04) as *const std::sync::atomic::AtomicU32) };
    let seqs = (queue + 0x08) as *const std::sync::atomic::AtomicU32;
    let items = (queue + 0x2008) as *const u64;
    larp_core::engage::add(larp_core::engage::Engage::TtasMpmcPops);

    let mut pos = dequeue_pos.load(Ordering::Relaxed);
    loop {
        let idx = (pos & MPMC_RING_MASK) as usize;
        // SAFETY: `idx < 2048`.
        let seq_cell = unsafe { &*seqs.add(idx) };
        let expected = pos.wrapping_add(1);
        let seq = seq_cell.load(Ordering::Acquire);
        let diff = seq.wrapping_sub(expected) as i32;
        if diff == 0 {
            match dequeue_pos.compare_exchange_weak(
                pos,
                expected,
                Ordering::AcqRel,
                Ordering::Relaxed,
            ) {
                Ok(_) => {
                    // SAFETY: slot `idx` is exclusively claimed by this consumer until `seq_cell` store.
                    let item = unsafe { *items.add(idx) };
                    seq_cell.store(pos.wrapping_add(MPMC_RING_STRIDE), Ordering::Release);
                    return item;
                }
                Err(new_pos) => {
                    std::hint::spin_loop();
                    pos = new_pos;
                }
            }
        } else if diff < 0 {
            return 0;
        } else {
            std::hint::spin_loop();
            pos = dequeue_pos.load(Ordering::Relaxed);
        }
    }
}

#[inline]
fn binary_gcd_u64(mut u: u64, mut v: u64) -> u64 {
    if u == 0 {
        return v;
    }
    if v == 0 {
        return u;
    }
    let shift = (u | v).trailing_zeros();
    u >>= u.trailing_zeros();
    loop {
        v >>= v.trailing_zeros();
        if u > v {
            std::mem::swap(&mut u, &mut v);
        }
        v -= u;
        if v == 0 {
            return u << shift;
        }
    }
}

/// Bit-exact `u64` match for `0x31E30`'s `(table_align.wrapping_mul(caller_align)) / gcd`:
/// uses zero-`DIV` fast paths for all power-of-two alignments (10/11 classes)
/// and class 9 (`0x30` = 48) with power-of-two `caller_align`, and Stein's
/// binary GCD for arbitrary odd/non-power-of-two `u64` inputs.
#[inline]
fn frameheap_lcm_exact(table_align: u64, caller_align: u64) -> Option<u64> {
    if table_align == 0 || caller_align == 0 {
        return None;
    }
    if table_align.is_power_of_two()
        && caller_align.is_power_of_two()
        && (table_align.trailing_zeros() + caller_align.trailing_zeros() < 64)
    {
        return Some(table_align.max(caller_align));
    }
    if table_align == 0x30 && caller_align.is_power_of_two() && caller_align <= (1u64 << 57) {
        return Some(if caller_align <= 16 { 0x30 } else { caller_align * 3 });
    }
    let g = binary_gcd_u64(table_align, caller_align);
    let lcm = table_align.wrapping_mul(caller_align) / g;
    (lcm != 0).then_some(lcm)
}

#[inline]
fn rem_fast_u64(x: u64, align: u64) -> u64 {
    if align.is_power_of_two() {
        x & (align - 1)
    } else if align == 0x30 {
        x % 0x30
    } else if align == 0x60 {
        x % 0x60
    } else if align == 0xC0 {
        x % 0xC0
    } else {
        x % align
    }
}

/// Bit-exact match for `0x55B0890(off, delta, align)` across all `u64` inputs (`align >= 1`).
#[inline]
fn frameheap_align_up_exact(off: u64, delta: u64, align: u64) -> u64 {
    let sum = delta.wrapping_add(off);
    if rem_fast_u64(sum, align) == 0 {
        off
    } else {
        let a = align.wrapping_add(sum).wrapping_sub(1);
        let b = align.wrapping_add(off).wrapping_sub(1);
        b.wrapping_sub(rem_fast_u64(a, align))
    }
}

/// Bit-exact match for `0x55B0C00(off, delta, align)` across all `u64` inputs (`align >= 1`).
#[inline]
fn frameheap_align_down_exact(off: u64, delta: u64, align: u64) -> u64 {
    let sum = delta.wrapping_add(off);
    off.wrapping_sub(rem_fast_u64(sum, align))
}

/// Core lock-free `g_frameheap` bump CAS loop matching `0x31E30`, returning `None`
/// if OOM is hit so the caller can delegate to the original crash-reporting path.
#[inline]
fn frameheap_bump_cas(
    state_slot: &std::sync::atomic::AtomicU64,
    size32: u32,
    is_reverse: bool,
    delta: u64,
    lcm: u64,
) -> Option<u32> {
    let mut state = state_slot.load(Ordering::Relaxed);
    if !is_reverse {
        loop {
            let low32 = state as u32 as u64;
            let high32 = (state >> 32) as u32;
            let aligned = frameheap_align_up_exact(low32, delta, lcm) as u32;
            let end = aligned.wrapping_add(size32);
            if (end as i32) > (high32 as i32) {
                return None;
            }
            // Matches `0x3209C`: `movsxd r8, esi; and rax, 0xFFFFFFFF00000000; or r8, rax`.
            let next = (end as i32 as i64 as u64) | (state & 0xFFFF_FFFF_0000_0000);
            match state_slot.compare_exchange_weak(
                state,
                next,
                Ordering::AcqRel,
                Ordering::Relaxed,
            ) {
                Ok(_) => {
                    larp_core::engage::add(larp_core::engage::Engage::TtasFrameheapFast);
                    return Some(aligned);
                }
                Err(cur) => {
                    std::hint::spin_loop();
                    state = cur;
                }
            }
        }
    } else {
        loop {
            let top = ((state >> 32) as u32).wrapping_sub(size32) & 0xFFFF_FF80;
            let aligned = frameheap_align_down_exact(top as u64, delta, lcm) as u32;
            if (state as i32) > (aligned as i32) {
                return None;
            }
            // Matches `0x31FAA`: `movsxd rcx, r14d; shl rax, 32; or rcx, rax`.
            let next = (state as i32 as i64 as u64) | ((aligned as u64) << 32);
            match state_slot.compare_exchange_weak(
                state,
                next,
                Ordering::AcqRel,
                Ordering::Relaxed,
            ) {
                Ok(_) => {
                    larp_core::engage::add(larp_core::engage::Engage::TtasFrameheapFast);
                    return Some(aligned);
                }
                Err(cur) => {
                    std::hint::spin_loop();
                    state = cur;
                }
            }
        }
    }
}

extern "system" fn frameheap_alloc_hook(
    size: u64,
    is_reverse: u64,
    class_idx: u64,
    caller_align: u64,
    heap_idx: u64,
) -> u64 {
    // SAFETY: detour trampoline for stock `0x31E30`.
    let original: extern "system" fn(u64, u64, u64, u64, u64) -> u64 =
        unsafe { std::mem::transmute(FRAMEHEAP_ALLOC_ORIG.load(Ordering::Acquire)) };
    let Some(state) = SPIN_FIX_STATE.get() else {
        return original(size, is_reverse, class_idx, caller_align, heap_idx);
    };
    let f = &state.fixes;
    let class = (class_idx as u32) as usize;
    // SAFETY: `frameheap_align_table` holds `u64` alignment entries indexed by `class_idx`.
    let table_align = unsafe { *((state.base + f.frameheap_align_table + class * 8) as *const u64) };
    let Some(lcm) = frameheap_lcm_exact(table_align, caller_align) else {
        return original(size, is_reverse, class_idx, caller_align, heap_idx);
    };

    let heap = (heap_idx as u32) as usize;
    // SAFETY: `g_frameheap` arrays are indexed by `heap_idx` (`u32`), matching `0x31EB2..0x31EE7`.
    let (delta, heap_base, state_slot) = unsafe {
        let bias = *((state.base + f.frameheap_bias + heap * 4) as *const u32) as u64;
        let heap_base = *((state.base + f.frameheap_base + heap * 8) as *const u64);
        let buf_base =
            *((state.base + f.frameheap_buffers + heap * f.frameheap_buffer_stride) as *const u64);
        let state_slot =
            &*((state.base + f.frameheap_state + heap * 8) as *const std::sync::atomic::AtomicU64);
        (bias.wrapping_add(heap_base).wrapping_sub(buf_base), heap_base, state_slot)
    };

    match frameheap_bump_cas(state_slot, size as u32, (is_reverse as u8) != 0, delta, lcm) {
        Some(offset) => (offset as u64).wrapping_add(heap_base),
        None => original(size, is_reverse, class_idx, caller_align, heap_idx),
    }
}

/// Installs the Scarlett spinlock, MPMC job-queue pop, and `g_frameheap`
/// DIV-elimination hooks when `W5-TTAS-SPINFIX=1`. Default-off (`0`) leaves
/// all three functions untouched in the title image.
pub fn spin_fixes(blake3_hex: &str, base: usize) {
    if !larp_core::opts::ttas_spinfix_enabled() {
        return;
    }
    let Some(fixes) = larp_game::hooks::hooks(blake3_hex).and_then(|h| h.spin_fixes) else {
        tracing::warn!("hook: none for this build ({TTAS_SPINFIX_OPT})");
        return;
    };
    let Some(tls_index) = larp_loader::title_tls_index() else {
        tracing::warn!("hook: {TTAS_SPINFIX_OPT} skipped because title TLS index is unknown");
        return;
    };

    // Pre-verify all three function prologues before placing any patch.
    for (name, fn_spec) in [
        ("sysCriticalSectionToken::Lock", fixes.critical_lock),
        ("mpmc_queue_pop_cas", fixes.mpmc_pop),
        ("frameheap_alloc", fixes.frameheap_alloc),
    ] {
        // SAFETY: mapped title code at `base + fn_spec.rva`.
        let bytes = unsafe {
            std::slice::from_raw_parts((base + fn_spec.rva) as *const u8, fn_spec.entry.len())
        };
        if bytes != fn_spec.entry {
            tracing::warn!(
                "hook: {name} at title+{:#x} does not match expected prologue; leaving {TTAS_SPINFIX_OPT} off",
                fn_spec.rva
            );
            return;
        }
    }

    let _ = SPIN_FIX_STATE.set(SpinFixState { fixes, base, tls_index });

    // SAFETY: prologues verified above, mapped at `base`, before any title code runs.
    // Place the `frameheap_alloc` detour first so near-page allocation succeeds before replacements.
    let heap_ok = unsafe {
        larp_loader::detour(
            base + fixes.frameheap_alloc.rva,
            fixes.frameheap_alloc.entry,
            fixes.frameheap_alloc.rip_relative,
            frameheap_alloc_hook as *const () as usize,
            &FRAMEHEAP_ALLOC_ORIG,
        )
    };
    let lock_ok = unsafe {
        larp_loader::replace(
            base + fixes.critical_lock.rva,
            fixes.critical_lock.entry,
            critical_lock_hook as *const () as usize,
        )
    };
    let mpmc_ok = unsafe {
        larp_loader::replace(
            base + fixes.mpmc_pop.rva,
            fixes.mpmc_pop.entry,
            mpmc_pop_hook as *const () as usize,
        )
    };

    match (&lock_ok, &mpmc_ok, &heap_ok) {
        (Ok(()), Ok(()), Ok(())) => tracing::info!(
            "hook: {TTAS_SPINFIX_OPT} active (0x{:x} TTAS lock, 0x{:x} MPMC pause, 0x{:x} DIV-free frameheap) ttas_partial_install=false",
            fixes.critical_lock.rva,
            fixes.mpmc_pop.rva,
            fixes.frameheap_alloc.rva
        ),
        _ => tracing::warn!(
            "hook: {TTAS_SPINFIX_OPT} partial status: lock={lock_ok:?}, mpmc={mpmc_ok:?}, frameheap={heap_ok:?} ttas_partial_install=true"
        ),
    }
}

#[cfg(test)]
mod spin_fix_tests {
    use super::*;
    use larp_core::engage::Engage::{TtasFrameheapFast, TtasLockSpins, TtasMpmcPops};
    use std::sync::atomic::{AtomicU32, AtomicU64};

    static ENGAGE_SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn engaged(counter: larp_core::engage::Engage) -> u64 {
        larp_core::engage::snapshot()[counter as usize]
    }

    #[repr(C, align(8))]
    struct MockCritSec {
        owner: AtomicU64,
        wait_sema: u64,
        recursion: u32,
        pad: [u32; 2],
        spin_cap: u32,
    }

    impl MockCritSec {
        fn new(spin_cap: u32) -> Self {
            Self {
                owner: AtomicU64::new(CS_FREE_OWNER),
                wait_sema: 0,
                recursion: 0,
                pad: [0; 2],
                spin_cap,
            }
        }

        fn unlock(&self) {
            let rec = (self as *const Self as usize + 0x10) as *mut u32;
            // SAFETY: current thread holds the lock in test.
            let next_rec = unsafe {
                *rec -= 1;
                *rec
            };
            if next_rec == 0 {
                let mut cur = self.owner.load(Ordering::Relaxed);
                loop {
                    let next = ((cur as u32).wrapping_sub(1) as u64) | CS_FREE_OWNER;
                    match self.owner.compare_exchange_weak(
                        cur,
                        next,
                        Ordering::Release,
                        Ordering::Relaxed,
                    ) {
                        Ok(_) => break,
                        Err(now) => cur = now,
                    }
                }
            }
        }
    }

    #[test]
    fn ttas_critical_section_preserves_recursion_contention_and_slow_wait_fallback() {
        let _serial = ENGAGE_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let cs = MockCritSec::new(1000);
        let addr = &cs as *const MockCritSec as usize;

        // 1. Uncontended + recursive re-entry + balanced unlock
        acquire_critical_section_ttas(addr, 42, |_, _, _| unreachable!());
        assert_eq!(cs.recursion, 1);
        assert_eq!(cs.owner.load(Ordering::Relaxed), (42u64 << 32) | 1);
        acquire_critical_section_ttas(addr, 42, |_, _, _| unreachable!());
        assert_eq!(cs.recursion, 2);
        cs.unlock();
        assert_eq!(cs.recursion, 1);
        cs.unlock();
        assert_eq!(cs.owner.load(Ordering::Relaxed), CS_FREE_OWNER);

        // 2. Slow-wait fallback when contended past spin_cap
        let contended = MockCritSec::new(4);
        contended.owner.store((99u64 << 32) | 1, Ordering::Relaxed);
        let c_addr = &contended as *const MockCritSec as usize;
        let slow_calls = AtomicU32::new(0);
        acquire_critical_section_ttas(c_addr, 77, |lock_ptr, tid, obs| {
            assert_eq!(tid, 77);
            assert_eq!(obs >> 32, 99);
            slow_calls.fetch_add(1, Ordering::Relaxed);
            // Simulate slow waiter taking ownership and setting recursion = 1 (`0xA7C330`).
            let word = unsafe { &*(lock_ptr as *const AtomicU64) };
            word.store((tid as u64) << 32 | 1, Ordering::Release);
            unsafe { *((lock_ptr + 0x10) as *mut u32) = 1 };
            1
        });
        assert_eq!(slow_calls.load(Ordering::Relaxed), 1);
        assert_eq!(contended.recursion, 1);
        contended.unlock();
        assert_eq!(contended.owner.load(Ordering::Relaxed), CS_FREE_OWNER);

        // 3. Multi-threaded contention across 8 threads
        let shared = MockCritSec::new(1000);
        let shared_addr = &shared as *const MockCritSec as usize;
        let counter = AtomicU64::new(0);
        std::thread::scope(|scope| {
            for t in 1..=8u32 {
                let counter_ref = &counter;
                let shared_ref = &shared;
                scope.spawn(move || {
                    for _ in 0..500 {
                        acquire_critical_section_ttas(shared_addr, t, |_, _, _| {
                            std::thread::yield_now();
                            0
                        });
                        // Recursive lock inside critical section
                        acquire_critical_section_ttas(shared_addr, t, |_, _, _| 0);
                        counter_ref.fetch_add(1, Ordering::Relaxed);
                        shared_ref.unlock();
                        shared_ref.unlock();
                    }
                });
            }
        });
        assert_eq!(counter.load(Ordering::Relaxed), 4000);
        assert_eq!(shared.owner.load(Ordering::Relaxed), CS_FREE_OWNER);
    }

    #[repr(C, align(64))]
    struct MockMpmcQueue {
        enqueue_pos: AtomicU32,
        dequeue_pos: AtomicU32,
        seqs: [AtomicU32; 2048],
        items: [u64; 2048],
    }

    impl MockMpmcQueue {
        fn new_at(start_seq: u32) -> Box<Self> {
            // SAFETY: zeroed allocation initialized immediately before return.
            let mut boxed: Box<Self> = unsafe { Box::new_zeroed().assume_init() };
            boxed.enqueue_pos = AtomicU32::new(start_seq);
            boxed.dequeue_pos = AtomicU32::new(start_seq);
            for i in 0..2048u32 {
                let s = start_seq.wrapping_add(i);
                boxed.seqs[(s & MPMC_RING_MASK) as usize] = AtomicU32::new(s);
            }
            boxed
        }

        fn push(&self, val: u64) -> bool {
            let mut pos = self.enqueue_pos.load(Ordering::Relaxed);
            loop {
                let idx = (pos & MPMC_RING_MASK) as usize;
                let seq = self.seqs[idx].load(Ordering::Acquire);
                let diff = seq.wrapping_sub(pos) as i32;
                if diff == 0 {
                    match self.enqueue_pos.compare_exchange_weak(
                        pos,
                        pos.wrapping_add(1),
                        Ordering::AcqRel,
                        Ordering::Relaxed,
                    ) {
                        Ok(_) => {
                            let items_ptr = self.items.as_ptr() as *mut u64;
                            unsafe { *items_ptr.add(idx) = val };
                            self.seqs[idx].store(pos.wrapping_add(1), Ordering::Release);
                            return true;
                        }
                        Err(cur) => pos = cur,
                    }
                } else if diff < 0 {
                    return false;
                } else {
                    pos = self.enqueue_pos.load(Ordering::Relaxed);
                }
            }
        }
    }

    #[test]
    fn mpmc_pop_matches_vyukov_semantics_across_wraparound_and_threads() {
        let _serial = ENGAGE_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        // Verify u32::MAX sequence wrap-around + empty queue behavior.
        let q = MockMpmcQueue::new_at(u32::MAX - 4);
        let q_addr = &*q as *const MockMpmcQueue as usize;
        assert_eq!(mpmc_pop_hook(q_addr), 0);
        for v in 1..=10u64 {
            assert!(q.push(v * 100));
        }
        for v in 1..=10u64 {
            assert_eq!(mpmc_pop_hook(q_addr), v * 100);
        }
        assert_eq!(mpmc_pop_hook(q_addr), 0);

        // Concurrent 4-producer x 8-consumer stress test.
        let total_per_prod = 1000u64;
        let sum_popped = AtomicU64::new(0);
        let count_popped = AtomicU64::new(0);
        std::thread::scope(|scope| {
            for p in 0..4u64 {
                let q_ref = &*q;
                scope.spawn(move || {
                    for i in 1..=total_per_prod {
                        let val = p * total_per_prod + i;
                        while !q_ref.push(val) {
                            std::thread::yield_now();
                        }
                    }
                });
            }
            for _ in 0..8 {
                let sum_ref = &sum_popped;
                let cnt_ref = &count_popped;
                scope.spawn(move || {
                    while cnt_ref.load(Ordering::Acquire) < 4 * total_per_prod {
                        let item = mpmc_pop_hook(q_addr);
                        if item != 0 {
                            sum_ref.fetch_add(item, Ordering::Relaxed);
                            cnt_ref.fetch_add(1, Ordering::Release);
                        } else {
                            std::thread::yield_now();
                        }
                    }
                });
            }
        });
        let n = 4 * total_per_prod;
        assert_eq!(count_popped.load(Ordering::Relaxed), n);
        assert_eq!(sum_popped.load(Ordering::Relaxed), n * (n + 1) / 2);
    }

    fn stock_euclidean_lcm(table_align: u64, caller_align: u64) -> Option<u64> {
        if table_align == 0 || caller_align == 0 {
            return None;
        }
        let (mut a, mut b) = if table_align >= caller_align {
            (table_align, caller_align)
        } else {
            (caller_align, table_align)
        };
        while b != 0 {
            let r = a % b;
            a = b;
            b = r;
        }
        let lcm = table_align.wrapping_mul(caller_align) / a;
        (lcm != 0).then_some(lcm)
    }

    fn stock_align_up(off: u64, delta: u64, align: u64) -> u64 {
        let sum = delta.wrapping_add(off);
        if sum % align == 0 {
            off
        } else {
            let a = align.wrapping_add(sum).wrapping_sub(1);
            let b = align.wrapping_add(off).wrapping_sub(1);
            b.wrapping_sub(a % align)
        }
    }

    fn stock_align_down(off: u64, delta: u64, align: u64) -> u64 {
        off.wrapping_sub(delta.wrapping_add(off) % align)
    }

    #[test]
    fn frameheap_lcm_and_align_are_bit_exact_across_all_u64_edge_cases() {
        let _serial = ENGAGE_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let classes = [0u64, 1, 3, 0x10, 0x20, 0x30, 0x40, 0x60, 0xFF, 1000, (1 << 63) + 1, u64::MAX];
        let mut aligns = vec![0u64, 1, 2, 3, 5, 6, 7, 9, 12, 15, 24, 48, 96, 127, 255, 1023, 65535, u64::MAX, u64::MAX - 1];
        for shift in 0..64 {
            aligns.push(1u64 << shift);
        }

        for &ta in &classes {
            for &ca in &aligns {
                assert_eq!(
                    frameheap_lcm_exact(ta, ca),
                    stock_euclidean_lcm(ta, ca),
                    "LCM mismatch for table_align={ta:#x}, caller_align={ca:#x}"
                );
            }
        }

        let offsets = [
            0u64, 1, 7, 15, 16, 31, 32, 47, 48, 49, 63, 64, 127, 128, 0x7FFF_FFFF, 0x8000_0000,
            0xFFFF_FF80, 0xFFFF_FFFF, u64::MAX - 128, u64::MAX - 1, u64::MAX,
        ];
        let deltas = [0u64, 1, 16, 0x30, 0x1_0000_0013, 0xFFFF_FFFF_FFFF_FF90, u64::MAX];
        let test_lcms = [1u64, 2, 4, 8, 16, 32, 0x30, 64, 0x60, 128, 0xC0, 256, 384, 512, 7, 99, 4096, 1 << 32];

        for &lcm in &test_lcms {
            for &off in &offsets {
                for &delta in &deltas {
                    assert_eq!(
                        frameheap_align_up_exact(off, delta, lcm),
                        stock_align_up(off, delta, lcm),
                        "align_up mismatch off={off:#x} delta={delta:#x} lcm={lcm:#x}"
                    );
                    assert_eq!(
                        frameheap_align_down_exact(off, delta, lcm),
                        stock_align_down(off, delta, lcm),
                        "align_down mismatch off={off:#x} delta={delta:#x} lcm={lcm:#x}"
                    );
                }
            }
        }

        // Verify forward & reverse bump CAS state word parity (including OOM boundary).
        let state = AtomicU64::new(0x0010_0000_0000_0003);
        let fwd = frameheap_bump_cas(&state, 0x40, false, 0, 0x30).unwrap();
        assert_eq!(fwd, 0x30);
        assert_eq!(state.load(Ordering::Relaxed), 0x0010_0000_0000_0070);

        let rev = frameheap_bump_cas(&state, 0x50, true, 0, 0x30).unwrap();
        let expected_top = (0x0010_0000u32.wrapping_sub(0x50)) & 0xFFFF_FF80;
        let expected_rev = stock_align_down(expected_top as u64, 0, 0x30) as u32;
        assert_eq!(rev, expected_rev);
        assert_eq!(state.load(Ordering::Relaxed) >> 32, expected_rev as u64);

        // OOM returns None without mutating state.
        let before = state.load(Ordering::Relaxed);
        assert_eq!(frameheap_bump_cas(&state, 0x0020_0000, false, 0, 0x10), None);
        assert_eq!(state.load(Ordering::Relaxed), before);
    }

    #[test]
    fn ttas_spin_mpmc_pop_and_frameheap_fast_paths_count_engagement() {
        let _serial = ENGAGE_SERIAL.lock().unwrap_or_else(|e| e.into_inner());

        let cs = MockCritSec::new(4);
        let addr = &cs as *const MockCritSec as usize;
        let spins = engaged(TtasLockSpins);
        acquire_critical_section_ttas(addr, 42, |_, _, _| unreachable!());
        cs.unlock();
        assert_eq!(engaged(TtasLockSpins), spins);
        cs.owner.store((7u64 << 32) | 1, Ordering::Relaxed);
        acquire_critical_section_ttas(addr, 42, |_, _, _| {
            cs.owner.store(CS_FREE_OWNER, Ordering::Relaxed);
            0
        });
        assert_eq!(cs.owner.load(Ordering::Relaxed) >> 32, 42);
        assert_eq!(engaged(TtasLockSpins), spins + 1);
        cs.unlock();

        let pops = engaged(TtasMpmcPops);
        let q = MockMpmcQueue::new_at(0);
        let q_addr = &*q as *const MockMpmcQueue as usize;
        assert_eq!(mpmc_pop_hook(q_addr), 0);
        assert!(q.push(9));
        assert_eq!(mpmc_pop_hook(q_addr), 9);
        assert_eq!(engaged(TtasMpmcPops), pops + 2);

        let fast = engaged(TtasFrameheapFast);
        let state = AtomicU64::new(0x0010_0000_0000_0003);
        assert_eq!(frameheap_bump_cas(&state, 0x40, false, 0, 0x30), Some(0x30));
        assert!(frameheap_bump_cas(&state, 0x50, true, 0, 0x30).is_some());
        assert_eq!(frameheap_bump_cas(&state, 0x0020_0000, false, 0, 0x10), None);
        assert_eq!(engaged(TtasFrameheapFast), fast + 2);
    }
}
