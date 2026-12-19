//! The title's first-person view, which no control of its reaches
//! (`larp_game::hooks::FirstPerson`): the settings' `first_person`, its
//! row of the menu, or F7.
//!
//! The title's own test for that view is true when its view mode is 2; its
//! camera selector then picks the first-person camera. While the option is
//! on, the mode is kept at 2 from the selector's entry ([`selecting`]),
//! which runs on the title's camera thread; switched off, the value found
//! there is put back. A short black cut, as when the title changes view.
//! The hook: `apps/larp` `hooks.rs` `first_person`.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

const FIRST_PERSON: u32 = 2;

static ON: AtomicBool = AtomicBool::new(false);
/// The mode is ours, and what the title's was.
static HELD: AtomicBool = AtomicBool::new(false);
static SAVED: AtomicU32 = AtomicU32::new(0);

/// The option's value (`crate::settings`).
pub fn set(on: bool) {
    ON.store(on, Ordering::Release);
}

pub fn on() -> bool {
    ON.load(Ordering::Acquire)
}

/// At the entry of the title's camera selector: the view mode at `mode`
/// is made first person while the option is on. Switched off, nothing
/// changes here: the selector still picks the first-person camera this
/// frame, and [`selected`] gives the title its mode back once it returns.
///
/// # Safety
/// `mode` is the title's view mode, readable and writable, on the thread
/// that selects the camera.
pub unsafe fn selecting(mode: *mut u32) {
    // SAFETY: the caller's view mode.
    let now = unsafe { mode.read_unaligned() };
    if on() && now != FIRST_PERSON {
        if !HELD.swap(true, Ordering::Relaxed) {
            SAVED.store(now, Ordering::Relaxed);
        }
        // SAFETY: as above.
        unsafe { mode.write_unaligned(FIRST_PERSON) };
    }
}

/// When the title's camera selector returns: switched off, the title's own
/// view mode is put back. Written here, between two frames, the title's
/// camera update sees the change at the start of the next frame, as with a
/// view change of its own, and readies its third-person camera before the
/// selector picks it. Written at the selector's entry (as before), the
/// selector picked a third-person camera not yet updated, which stood at
/// the map's origin, in the sea, for two frames: the underwater sound and
/// splash on leaving first person.
///
/// # Safety
/// As [`selecting`].
pub unsafe fn selected(mode: *mut u32) {
    if !on() && HELD.swap(false, Ordering::Relaxed) {
        // SAFETY: the caller's view mode.
        unsafe { mode.write_unaligned(SAVED.load(Ordering::Relaxed)) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn holds_first_person_and_gives_the_titles_mode_back_after_the_selector() {
        let mut mode = 1u32;
        // SAFETY: a u32 of the test's own.
        let mut frame = |at_entry: &mut u32| unsafe {
            selecting(&mut mode);
            *at_entry = mode;
            selected(&mut mode);
            mode
        };
        let mut seen = 0;
        assert_eq!((frame(&mut seen), seen), (1, 1));
        set(true);
        assert_eq!((frame(&mut seen), seen), (FIRST_PERSON, FIRST_PERSON));
        // Held: a second look does not take 2 for the title's mode.
        assert_eq!((frame(&mut seen), seen), (FIRST_PERSON, FIRST_PERSON));
        set(false);
        // The selector still sees first person in the frame it is switched off,
        // and the title's mode is back once it returns.
        assert_eq!((frame(&mut seen), seen), (1, FIRST_PERSON));
        assert_eq!((frame(&mut seen), seen), (1, 1));
    }
}
