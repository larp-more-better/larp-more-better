//! Ultrawide interface layout on a stage as wide as the output.
//!
//! In-world markers are placed as shares of the interface stage, so they only
//! line up with the 3D view when both have the same shape. The stage is
//! therefore always as wide as the output, and "centered" is made here, by the
//! title's own layout, instead of by a 16:9 stage in the middle.
//!
//! The title lays the contents of its HUD and menus out inside `uiSafezone`
//! elements, and leaves backgrounds, fades, blur and the map outside them.
//! One function arranges every such element's children: it takes
//! `(1 - X) * width` off the stage, half on each side, X being the player's
//! Safe Zone. "centered" keeps that and measures X against the 16:9 middle
//! of the stage instead of the whole of it. It is computed from the width and
//! height of the surface being laid out, so any aspect comes out exact and
//! interface drawn to a 16:9 texture is left as it was.
//!
//! Loading art: the title's loading movies are 16:9 and set to cover the
//! viewport, which crops their top and bottom on a wider one. They are shown
//! whole instead. The method is VI-Ultrawide's (outcome, GPL-3.0).
//!
//! The patch sites and stubs are from UnknownSafe's pull request #721 (GPL-3.0).

use std::sync::atomic::{AtomicUsize, Ordering};

const RETAIL: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";

/// `vsubss xmm1, xmm0, [rdi+0x1f0]`: 1 - X, with xmm0 = 1, xmm8 the stage's
/// width, xmm9 its height, rdi the element. rax, xmm2 and the flags are dead.
const SAFE_X: usize = 0x005c_6269;
const SAFE_X_CODE: [u8; 8] = [0xc5, 0xfa, 0x5c, 0x8f, 0xf0, 0x01, 0x00, 0x00];

/// `vcvtsi2ss xmm9, xmm0, rax; vcvtsi2ss xmm8, xmm0, rcx` a little before:
/// the stage's height and width, rdi the element. rax, rcx, rdx, r8, r9 and
/// the flags are dead after them.
const STAGE_SIZE: usize = 0x005c_6243;
const STAGE_SIZE_CODE: [u8; 10] = [0xc4, 0x61, 0xfa, 0x2a, 0xc8, 0xc4, 0x61, 0xfa, 0x2a, 0xc1];

/// joaat("safeframe_hud"), the style of just the three safe zones that hold
/// markers of points in the world (compass, points of interest, in-world
/// prompts). Those belong over the point they mark, so keep the full width.
const WORLD_STYLE: u32 = 0xa1a0_8c01;

/// `MovieImpl`'s view update (rcx: the movie) and, inside it, its read of
/// the scale mode (`mov eax, [rsi+0xf0]`).
const VIEW_UPDATE: usize = 0x013c_c090;
const VIEW_UPDATE_CODE: [u8; 11] = [
    0x56, 0x57, 0x55, 0x53, 0x48, 0x81, 0xec, 0xc8, 0x00, 0x00, 0x00,
];
const SCALE_MODE: usize = 0x013c_c16f;
const SCALE_MODE_CODE: [u8; 6] = [0x8b, 0x86, 0xf0, 0x00, 0x00, 0x00];

static WIDEST: f32 = 16.0 / 9.0;
static VIEW_UPDATE_ORIG: AtomicUsize = AtomicUsize::new(0);

/// The code that stands in for [`SAFE_X_CODE`]: xmm1 = 1 - X * min(1,
/// `widest` * height / width), and 1 - X for an element of style `skip`.
fn safe_x_stub(widest: usize, skip: u32) -> Vec<u8> {
    let mut code = vec![0xc5, 0xf8, 0x28, 0xd0]; // vmovaps xmm2, xmm0
    code.extend_from_slice(&[0x81, 0xbf, 0x2c, 0x01, 0x00, 0x00]); // cmp dword [rdi+0x12c], skip
    code.extend_from_slice(&skip.to_le_bytes());
    code.extend_from_slice(&[0x74, 0x17]); // je done
    code.extend_from_slice(&[0x48, 0xb8]); // mov rax, widest
    code.extend_from_slice(&(widest as u64).to_le_bytes());
    code.extend_from_slice(&[0xc5, 0xb2, 0x59, 0x10]); // vmulss xmm2, xmm9, [rax]
    code.extend_from_slice(&[0xc4, 0xc1, 0x6a, 0x5e, 0xd0]); // vdivss xmm2, xmm2, xmm8
    code.extend_from_slice(&[0xc5, 0xea, 0x5d, 0xd0]); // vminss xmm2, xmm2, xmm0
    // done:
    code.extend_from_slice(&[0xc5, 0xea, 0x59, 0x97, 0xf0, 0x01, 0x00, 0x00]); // vmulss xmm2, xmm2, [rdi+0x1f0]
    code.extend_from_slice(&[0xc5, 0xfa, 0x5c, 0xca]); // vsubss xmm1, xmm0, xmm2
    code.push(0xc3);
    code
}

/// The code that stands in for [`STAGE_SIZE_CODE`]. Safe zones measure
/// themselves against the stage, wherever they are. One in a page of 3840 units
/// that stands in the middle of another's (the pages of the mini-games) would
/// be as wide as the screen, its corner's prompts beside the page: for those
/// the stage is 16:9.
fn stage_size_stub() -> Vec<u8> {
    vec![
        0x4c, 0x8b, 0x07, // mov r8, [rdi] (the safe zones' class)
        0x48, 0x89, 0xfa, // mov rdx, rdi
        0x49, 0x89, 0xd1, // up: mov r9, rdx
        0x48, 0x8b, 0x52, 0x70, // mov rdx, [rdx+0x70] (what it is in)
        0x48, 0x85, 0xd2, // test rdx, rdx
        0x74, 0x1f, // je out
        0x4c, 0x39, 0x02, // cmp [rdx], r8
        0x75, 0xef, // jne up
        0x41, 0x81, 0x79, 0x48, 0x00, 0x00, 0x70, 0x45, // cmp dword [r9+0x48], 3840.0
        0x75, 0x10, // jne out
        0x48, 0x69, 0xd0, 0x1d, 0xc7, 0x71, 0x1c, // imul rdx, rax, 16/9 * 2^28
        0x48, 0xc1, 0xea, 0x1c, // shr rdx, 28
        0x39, 0xd1, // cmp ecx, edx
        0x0f, 0x47, 0xca, // cmova ecx, edx
        // out:
        0xc4, 0x61, 0xfa, 0x2a, 0xc8, // vcvtsi2ss xmm9, xmm0, rax
        0xc4, 0x61, 0xfa, 0x2a, 0xc1, // vcvtsi2ss xmm8, xmm0, rcx
        0xc3, // ret
    ]
}

/// The code that stands in for [`SCALE_MODE_CODE`]: NoBorder (3) reads as
/// ShowAll (1) on a viewport wider than 16:9. rcx and rdx are dead.
fn scale_mode_stub() -> Vec<u8> {
    vec![
        0x8b, 0x86, 0xf0, 0x00, 0x00, 0x00, // mov eax, [rsi+0xf0]
        0x83, 0xf8, 0x03, // cmp eax, 3
        0x75, 0x1b, // jne out
        0x8b, 0x8e, 0xb8, 0x00, 0x00, 0x00, // mov ecx, [rsi+0xb8] (width)
        0x6b, 0xc9, 0x09, // imul ecx, ecx, 9
        0x8b, 0x96, 0xbc, 0x00, 0x00, 0x00, // mov edx, [rsi+0xbc] (height)
        0xc1, 0xe2, 0x04, // shl edx, 4
        0x39, 0xd1, // cmp ecx, edx
        0x7e, 0x05, // jle out
        0xb8, 0x01, 0x00, 0x00, 0x00, // mov eax, 1
        0xc3, // out: ret
    ]
}

/// The 16:9 middle (left, width) of a viewport wider than that.
fn middle(left: i32, width: i32, height: i32) -> Option<(i32, i32)> {
    let stage = i32::try_from(i64::from(height) * 16 / 9).ok()?;
    (height > 0 && stage < width).then(|| (left + (width - stage) / 2, stage))
}

/// The loading movies' layers reach past their stage (they were made to be
/// cropped), so a movie shown whole is also clipped to it. The title hands
/// the viewport back unclipped each time it changes, and this runs after.
unsafe extern "system" fn view_update(movie: *mut u8, a: usize, b: usize, c: usize) -> usize {
    // SAFETY: the title's live movie, on its own thread; the fields are
    // those its view update reads (viewport at +0xa8).
    unsafe {
        let field = |at: usize| movie.add(at).cast::<i32>();
        if field(0xf0).read_unaligned() == 3 {
            let (left, top) = (field(0xb0).read_unaligned(), field(0xb4).read_unaligned());
            let (width, height) = (field(0xb8).read_unaligned(), field(0xbc).read_unaligned());
            if let Some((at, stage)) = middle(left, width, height) {
                field(0xc0).write_unaligned(at);
                field(0xc4).write_unaligned(top);
                field(0xc8).write_unaligned(stage);
                field(0xcc).write_unaligned(height);
                let flags = field(0xd0);
                flags.write_unaligned(flags.read_unaligned() | 4); // use the scissor
            }
        }
        let original: unsafe extern "system" fn(*mut u8, usize, usize, usize) -> usize =
            std::mem::transmute(VIEW_UPDATE_ORIG.load(Ordering::Acquire));
        original(movie, a, b, c)
    }
}

/// Whether the output is wider than 16:9, so that the stage is too.
pub fn wider_than_16_9((width, height): (u32, u32)) -> bool {
    u64::from(width) * 9 > u64::from(height) * 16
}

/// Before the title runs, with the wide virtual stage installed.
pub fn install(hash: &str, base: usize, edges: bool, output: (u32, u32)) {
    if hash != RETAIL || !wider_than_16_9(output) {
        return;
    }
    if edges {
        println!("hud            layout: screen edges");
    } else {
        let stub = safe_x_stub(&raw const WIDEST as usize, WORLD_STYLE);
        // SAFETY: whole instructions of the hash-verified image that no
        // branch enters inside; the stub keeps every live register.
        match unsafe { larp_loader::call_stub(base + SAFE_X, &SAFE_X_CODE, &stub) } {
            Ok(()) => println!("hud            layout: contents in the 16:9 middle, in-world markers full width"),
            Err(e) => println!("hud            layout: not centered: {e}"),
        }
    }
    // SAFETY: as above.
    let pages = unsafe { larp_loader::call_stub(base + STAGE_SIZE, &STAGE_SIZE_CODE, &stage_size_stub()) };
    if let Err(e) = pages {
        println!("hud            mini-game pages: left as they are: {e}");
    }
    // SAFETY: as above; the detour is of a whole function's entry.
    let art = unsafe {
        larp_loader::detour(
            base + VIEW_UPDATE,
            &VIEW_UPDATE_CODE,
            &[],
            view_update as *const () as usize,
            &VIEW_UPDATE_ORIG,
        )
        .and_then(|()| larp_loader::call_stub(base + SCALE_MODE, &SCALE_MODE_CODE, &scale_mode_stub()))
    };
    match art {
        Ok(()) => println!("hud            loading art: shown whole"),
        Err(e) => println!("hud            loading art: left as it is: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        SAFE_X_CODE, SCALE_MODE_CODE, STAGE_SIZE_CODE, WIDEST, WORLD_STYLE, middle, safe_x_stub, scale_mode_stub,
        stage_size_stub, wider_than_16_9,
    };
    use iced_x86::{Decoder, DecoderOptions, Mnemonic};

    /// Runs the stub as the title does, on an element of `style` whose Safe
    /// Zone is `x`, and gives the width of its contents.
    fn contents_width(style: u32, x: f32, (width, height): (f32, f32)) -> f32 {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc};
        let mut element = [0u8; 0x200];
        element[0x12c..0x130].copy_from_slice(&style.to_le_bytes());
        element[0x1f0..0x1f4].copy_from_slice(&x.to_le_bytes());
        let stub = safe_x_stub(&raw const WIDEST as usize, WORLD_STYLE);
        let taken: f32;
        // SAFETY: a fresh page holding the stub, which only reads `element`
        // and `WIDEST`; every register it writes is declared.
        unsafe {
            let page = VirtualAlloc(std::ptr::null(), 4096, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE);
            assert!(!page.is_null());
            std::ptr::copy_nonoverlapping(stub.as_ptr(), page.cast(), stub.len());
            std::arch::asm!(
                "call {page}",
                page = in(reg) page,
                in("rdi") element.as_ptr(),
                inout("xmm0") 1.0f32 => _,
                out("xmm1") taken,
                in("xmm8") width,
                in("xmm9") height,
                out("rax") _,
                clobber_abi("system"),
            );
        }
        width * (1.0 - taken)
    }

    #[test]
    fn centered_contents_stay_16_9_and_in_world_markers_span_the_output() {
        if !std::arch::is_x86_feature_detected!("avx") {
            return;
        }
        for stage in [(5160.0, 2160.0), (7680.0, 2160.0), (5184.0, 2160.0)] {
            assert!((contents_width(7, 1.0, stage) - 3840.0).abs() < 0.1, "{stage:?}");
            assert!((contents_width(7, 0.9, stage) - 3456.0).abs() < 0.1, "{stage:?}");
            assert!((contents_width(WORLD_STYLE, 1.0, stage) - stage.0).abs() < 0.1, "{stage:?}");
        }
        // A 16:9 surface is laid out as the title does.
        assert!((contents_width(7, 0.9, (3840.0, 2160.0)) - 3456.0).abs() < 0.1);
    }

    #[test]
    fn stubs_decode_and_their_branches_land_on_instructions() {
        for code in [safe_x_stub(0x1234_5678_9abc, 7), stage_size_stub(), scale_mode_stub()] {
            assert!(code.len() <= 64);
            let all: Vec<_> = Decoder::with_ip(64, &code, 0, DecoderOptions::NONE).into_iter().collect();
            assert!(all.iter().all(|i| !i.is_invalid()));
            assert_eq!(all.last().unwrap().mnemonic(), Mnemonic::Ret);
            for branch in all.iter().filter(|i| i.is_jcc_short()) {
                assert!(all.iter().any(|i| i.ip() == branch.near_branch_target()));
            }
        }
        for old in [&SAFE_X_CODE[..], &STAGE_SIZE_CODE, &SCALE_MODE_CODE] {
            assert!(old.len() >= 5); // room for the call
        }
    }

    #[test]
    fn loading_art_is_shown_in_the_16_9_middle_of_a_wider_viewport_only() {
        assert_eq!(middle(0, 5120, 1440), Some((1280, 2560)));
        assert_eq!(middle(0, 3440, 1440), Some((440, 2560)));
        assert_eq!(middle(0, 2560, 1440), None);
        assert_eq!(middle(0, 2560, 1600), None);
        assert_eq!(middle(0, 2560, 0), None);
    }

    #[test]
    fn only_outputs_wider_than_16_9_are_laid_out_here() {
        for res in [(2560, 1080), (3440, 1440), (3840, 1600), (5120, 1440), (5120, 2160)] {
            assert!(wider_than_16_9(res), "{res:?}");
        }
        for res in [(3840, 2160), (2560, 1440), (2560, 1600), (1920, 1200)] {
            assert!(!wider_than_16_9(res), "{res:?}");
        }
    }
}
