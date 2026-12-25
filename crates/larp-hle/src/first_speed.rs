//! The speed the title stores for an object that had no place the frame before, for the supported
//! build.
//!
//! When the title takes an entity's state over into its drawable (title+0x8_EEE0) it stores how far the
//! drawable moved: the entity's position less the one the drawable still has, packed into 32 bits at
//! `drawable+0xF4`. Every record of the ray tracing scene's table carries that word, and the ray traced
//! passes read it as the speed of what a ray hit; the sun shadows give up the smoothing over time where
//! the caster moves. A drawable just made, as when an object changes to its next level of detail, has
//! no place yet, so its first "speed" is its whole position on the map, thousands of metres in one
//! frame. A thing that stands still is not taken over again, so the word stays: the shadow of a fence
//! was dots for as long as the camera moved.
//!
//! This stores 0 for a drawable whose old position is 0, 0, 0, and for a move of 64 m or more in one
//! frame, faster than anything the title moves. Any other speed is stored as it was. Off with
//! `LARP_FIRST_SPEED=0`. The image's BLAKE3 hash is checked, and the bytes of the site before anything
//! is written.

/// The first 16 hex digits of the supported build's BLAKE3 hash.
const KNOWN_BUILD: &str = "b99f876b74d4a77f";

/// `mov [rdi+0xF4], eax`: the packed move (eax) goes into the drawable (rdi). `rsi` points at the
/// drawable's old matrix, its position in whole metres at `+0x30`; the title loads `rax`, `rcx` and the
/// flags anew before it reads them again.
const STORE: usize = 0x0008_fbd8;
const STORE_OLD: [u8; 6] = [0x89, 0x87, 0xf4, 0x00, 0x00, 0x00];
/// Stand-in. The word is three signed parts of nine bits and their shared exponent in the top five; from
/// the exponent 22 on the largest part is 64 m or more.
///
/// ```text
/// mov ecx, [rsi+0x30]; or ecx, [rsi+0x34]; or ecx, [rsi+0x38]; jz none
/// cmp eax, 22 << 27; jb keep
/// none: xor eax, eax
/// keep: mov [rdi+0xf4], eax; ret
/// ```
const STORE_STUB: [u8; 27] = [
    0x8b, 0x4e, 0x30, 0x0b, 0x4e, 0x34, 0x0b, 0x4e, 0x38, 0x74, 0x07, 0x3d, 0x00, 0x00, 0x00, 0xb0,
    0x72, 0x02, 0x31, 0xc0, 0x89, 0x87, 0xf4, 0x00, 0x00, 0x00, 0xc3,
];

fn enabled(raw: Option<&str>) -> bool {
    !raw.is_some_and(|v| v.trim() == "0")
}

/// # Safety
/// `base` is the mapped title image and no title thread runs yet.
pub unsafe fn install(blake3_hex: &str, base: usize) {
    if !enabled(std::env::var("LARP_FIRST_SPEED").ok().as_deref()) {
        return;
    }
    if !blake3_hex.to_ascii_lowercase().starts_with(KNOWN_BUILD) {
        return;
    }
    // SAFETY: the caller's promise; `call_stub` checks the site's bytes before it writes anything. No
    // branch enters the instruction but at its start.
    match unsafe { larp_loader::call_stub(base + STORE, &STORE_OLD, &STORE_STUB) } {
        Ok(()) => tracing::info!(
            "first speed: an object that had no place the frame before stands still (LARP_FIRST_SPEED=0 turns it off)"
        ),
        Err(e) => tracing::warn!(error = ?e, "first speed: not installed"),
    }
}

#[cfg(test)]
mod tests {
    use super::{STORE_OLD, STORE_STUB, enabled};

    #[test]
    fn on_unless_zero() {
        assert!(enabled(None));
        assert!(enabled(Some("1")));
        assert!(!enabled(Some(" 0 ")));
    }

    /// The title's packing: signs in bits 0, 9 and 18, eight bits above each, the shared exponent on top.
    #[cfg(all(windows, target_arch = "x86_64"))]
    fn pack(v: [f32; 3]) -> u32 {
        let most = v.iter().fold(0f32, |m, c| m.max(c.abs()));
        let exponent = if most == 0.0 {
            0
        } else {
            (most.log2().floor() as i32 + 16).clamp(0, 31)
        };
        v.iter()
            .enumerate()
            .fold((exponent as u32) << 27, |w, (i, c)| {
                let part = ((c.abs() / 2f32.powi(exponent - 24)) as u32) & 0x1fe;
                w | (part | u32::from(*c < 0.0)) << (9 * i)
            })
    }

    #[cfg(all(windows, target_arch = "x86_64"))]
    fn stored(old_position: [i32; 3], word: u32) -> u32 {
        use std::sync::OnceLock;
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn VirtualAlloc(at: *mut u8, len: usize, kind: u32, protect: u32) -> *mut u8;
        }
        static CODE: OnceLock<usize> = OnceLock::new();
        let code = *CODE.get_or_init(|| {
            // SAFETY: a page of our own, for the stub's bytes.
            unsafe {
                let page = VirtualAlloc(std::ptr::null_mut(), 0x1000, 0x3000, 0x40);
                assert!(!page.is_null());
                std::ptr::copy_nonoverlapping(STORE_STUB.as_ptr(), page, STORE_STUB.len());
                page as usize
            }
        });
        let mut matrix = [0i32; 16];
        matrix[12..15].copy_from_slice(&old_position);
        // What the fraction word holds is no part of the test.
        matrix[15] = 0x1234;
        let mut drawable = [0xffff_ffffu32; 0x100 / 4];
        // SAFETY: the stub reads the matrix, writes the one word of the drawable, and changes eax, ecx
        // and the flags.
        unsafe {
            std::arch::asm!(
                "call {code}",
                code = in(reg) code,
                inout("eax") word => _,
                out("ecx") _,
                in("rsi") matrix.as_ptr(),
                in("rdi") drawable.as_mut_ptr(),
            );
        }
        assert!(
            drawable
                .iter()
                .enumerate()
                .all(|(i, w)| i == 0xf4 / 4 || *w == 0xffff_ffff)
        );
        drawable[0xf4 / 4]
    }

    #[cfg(all(windows, target_arch = "x86_64"))]
    #[test]
    fn a_first_place_is_no_move_and_real_moves_stay() {
        // A fence by the motel, as read from the title's table: its position, not a speed.
        assert_eq!(stored([0, 0, 0], 0xe011_b54f), 0);
        assert_eq!(stored([-5332, 3505, 66], 0xe011_b54f), 0);
        // Near the map's origin the position is small: the old place tells.
        assert_eq!(stored([0, 0, 0], pack([12.0, -30.0, 5.0])), 0);
        // A walk, a car, a jet at 30 frames a second.
        for v in [
            [0.0244f32, -0.05, 0.0],
            [1.5, 0.2, -0.01],
            [-10.0, 12.0, 3.0],
            [0.0, 63.0, 0.0],
        ] {
            assert_eq!(stored([-5332, 3505, 66], pack(v)), pack(v), "{v:?}");
            assert_eq!(stored([0, 3505, 0], pack(v)), pack(v), "{v:?}");
        }
        assert_eq!(stored([0, 0, -7], 0), 0);
        assert_eq!(stored([5, 5, 5], pack([0.0, 64.0, 0.0])), 0);
    }

    #[test]
    fn the_stand_in_ends_with_the_store_and_a_return() {
        assert_eq!(STORE_STUB[20..26], STORE_OLD);
        assert_eq!(STORE_STUB.last(), Some(&0xc3));
    }
}
