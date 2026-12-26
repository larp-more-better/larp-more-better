//! Native pause actions for the identified Series build.

mod desktop;
pub mod exitgame;
pub(crate) mod offsets;

use larp_loader::{LoadedImage, callhook};

/// Enables the title's existing Exit row when the pause provider opens.
///
/// # Safety
/// The dispatcher is installed on the supported image and title threads have not started.
pub unsafe fn install(image: &LoadedImage) -> Result<(), &'static str> {
    if !exitgame::enabled() {
        return Ok(());
    }
    let at = image.code_address(offsets::EXIT_ARGUMENT).map_err(|_| "invalid pause provider")?;
    let setter = image.code_address(offsets::EXIT_SETTER).map_err(|_| "invalid Exit visibility setter")?;
    // SAFETY: both addresses are in the identified image. Match the provider member
    // and the complete argument/call sequence before changing the visibility input.
    if unsafe { *(setter as *const [u8; 15]) } != offsets::EXIT_SETTER_BYTES
        || unsafe { *(at as *const [u8; 8]) } != offsets::EXIT_CALL
    {
        return Err("unexpected Exit visibility binding");
    }
    exitgame::install()?;
    // SAFETY: install only on the same recognized build before title threads start.
    unsafe { callhook::patch_bytes(at, &offsets::EXIT_CALL, &offsets::ALWAYS_SHOW_EXIT) }
        .map_err(|_| "failed to enable native Exit visibility")?;
    if std::env::var("LMB_ESC_EXIT").as_deref() != Ok("0") {
        // SAFETY: the image identity and stopped-thread requirement are the same.
        if let Err(why) = unsafe { desktop::install(image) } {
            tracing::warn!(why, "pause menu: extra Exit to Desktop row unavailable");
        }
    }
    Ok(())
}
