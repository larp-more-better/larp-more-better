//! The interface on a screen wider than 16:9, in the native build.
//!
//! The title gets an interface as wide as the screen: its size, the pool of
//! its surfaces and that its shape is kept are values the native build reads
//! at the start (`baked_v2`). What the title lays out in it, films,
//! mini-games and pages, is put in place by [`crate::hud_center`]. Nothing
//! of this is there on a screen of 16:9 or a taller one, nor with
//! `LARP_EXPERIMENTAL_VIRTUAL_HUD=0`, which keeps the interface a picture of
//! 16:9 in the middle.
//!
//! The title frames cutscenes and its idle camera 2:1 with black bars, on a
//! wider screen at the sides besides those at the top and bottom. The ones
//! at the sides go; those at the top and bottom stay, across the whole
//! width. `LARP_NO_LETTERBOX` set to on or off is as without this.

use crate::letterbox::{Mode, resolve_mode};
use larp_hle::modules::d3d12x as gpu;
use larp_loader::DetourError;

const RETAIL: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";

/// Where the title works out the bars and stores them, a call of the native
/// build's own (and what is left of the instructions it stands for), with
/// the bars as xmm2 * xmm0: their height, and the width of those at the
/// sides. It needs xmm0 no more. And where the two are kept.
const BARS: usize = 0x0191_4942;
const BARS_CODE: usize = 12;
const BARS_HEIGHT: usize = 0x098c_16d8;

/// Asks for the wide interface if `output` is wider than 16:9, before
/// anything reads whether there is one.
pub(crate) fn turn_on(hash: &str, output: (u32, u32), series_s: bool) {
    if series_s || hash != RETAIL || !wide(output) {
        return;
    }
    if let Some(stage) = gpu::wide_stage(output) {
        gpu::enable_auto_virtual_hud();
        if gpu::virtual_hud() {
            gpu::set_active_virtual_size(stage);
        }
    }
}

fn wide(output: (u32, u32)) -> bool {
    u64::from(output.0) * 9 > u64::from(output.1) * 16
}

/// The interface's size and the output's, if [`turn_on`] has asked for it.
pub(crate) fn layout() -> Option<((u32, u32), (u32, u32))> {
    let output = larp_core::NATIVE_OUTPUT.get().copied()?;
    let stage = gpu::virtual_hud()
        .then(larp_gpu::hud_layout::active_virtual_size)
        .flatten()?;
    Some((stage, output))
}

/// Before the title runs, with the values of the wide interface set.
pub(crate) fn install(hash: &str, base: usize, stage: (u32, u32), output: (u32, u32)) {
    println!(
        "hud            interface {}x{} on {}x{}",
        stage.0, stage.1, output.0, output.1
    );
    crate::hud_center::install(hash, base, gpu::selected_edges(), output);
    let env = |key| std::env::var(key).ok();
    let mode = resolve_mode(
        env("LARP_NO_LETTERBOX").as_deref(),
        env("LARP_ULTRAWIDE_LETTERBOX").as_deref(),
    );
    if !matches!(mode, Ok(Mode::Always | Mode::Off)) {
        match keep_bars(base) {
            Ok(()) => {
                println!("hud            cutscene bars: at the top and bottom, none at the sides")
            }
            Err(e) => println!("hud            cutscene bars: none: {e}"),
        }
    }
}

fn keep_bars(base: usize) -> Result<(), DetourError> {
    let at = base + BARS;
    // SAFETY: inside the mapped image of the build checked in `turn_on`.
    let now = unsafe { (at as *const [u8; BARS_CODE]).read_unaligned() };
    if now[0] != 0xe8 || now[5..].iter().any(|&b| b != 0x90) {
        return Err(DetourError::OtherCode(at));
    }
    // SAFETY: a call and no-ops that no branch enters inside; the stub does
    // what the call did, but for the width of the bars at the sides, which
    // stays 0 as the title starts it.
    unsafe { larp_loader::call_stub(at, &now, &bars_stub(base + BARS_HEIGHT)) }
}

/// The bars' height stored at `height`, and no width beside it.
fn bars_stub(height: usize) -> Vec<u8> {
    let mut code = vec![0xc5, 0xe8, 0x59, 0xc0]; // vmulps xmm0, xmm2, xmm0
    code.push(0x50); // push rax
    code.extend_from_slice(&[0x48, 0xb8]); // mov rax, height
    code.extend_from_slice(&(height as u64).to_le_bytes());
    code.extend_from_slice(&[0xc5, 0xfa, 0x11, 0x00]); // vmovss [rax], xmm0
    code.push(0x58); // pop rax
    code.push(0xc3); // ret
    code
}

#[cfg(test)]
mod tests {
    use super::{bars_stub, wide};

    #[test]
    fn only_screens_wider_than_16_9_get_the_wide_interface() {
        for output in [
            (2560, 1080),
            (3440, 1440),
            (3840, 1080),
            (3840, 1600),
            (5120, 1440),
            (5120, 2160),
        ] {
            assert!(wide(output), "{output:?}");
        }
        for output in [(3840, 2160), (2560, 1440), (1920, 1200), (2560, 1600)] {
            assert!(!wide(output), "{output:?}");
        }
    }

    #[test]
    fn the_bars_stub_stores_the_height_alone() {
        use iced_x86::{Code, Decoder, DecoderOptions};
        let code = bars_stub(0x1_4000_0000);
        let decoded: Vec<Code> = Decoder::new(64, &code, DecoderOptions::NONE)
            .iter()
            .map(|i| i.code())
            .collect();
        assert_eq!(
            decoded,
            [
                Code::VEX_Vmulps_xmm_xmm_xmmm128,
                Code::Push_r64,
                Code::Mov_r64_imm64,
                Code::VEX_Vmovss_m32_xmm,
                Code::Pop_r64,
                Code::Retnq,
            ]
        );
    }
}
