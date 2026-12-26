//! `LARP_PAD_RECONNECT_GRACE_MS`: a pad slot that empties stays connected,
//! at rest, for this long. A pad back in it by then is one the title never
//! saw go: a title that reads one controller picks another when its own
//! disconnects, and does not take the first back when it returns (a
//! DualSense on a cable that drops off USB for a second or two).
use super::{PADS, PadState};

/// Without `LARP_PAD_RECONNECT_GRACE_MS`, in microseconds.
pub(super) const DEFAULT_GRACE_US: u64 = 20_000_000;

/// The grace in microseconds for `LARP_PAD_RECONNECT_GRACE_MS`'s value
/// (milliseconds; `0` turns it off).
pub(super) fn grace_us(raw: Option<&str>) -> u64 {
    let raw = raw.map(str::trim).unwrap_or("");
    if raw.is_empty() {
        return DEFAULT_GRACE_US;
    }
    match raw.parse::<u64>() {
        Ok(ms) => ms.saturating_mul(1000),
        Err(error) => {
            tracing::warn!(value = raw, %error, "LARP_PAD_RECONNECT_GRACE_MS is not a number of milliseconds; using the default");
            DEFAULT_GRACE_US
        }
    }
}

/// Per host slot: since when its pad is missing while the title still sees
/// it connected.
#[derive(Default)]
pub(super) struct Grace {
    missing_since: [Option<u64>; PADS],
}

impl Grace {
    /// What the title is to see in `slot` this poll: `pad` when there is
    /// one, else a pad at rest while the slot the title sees as `connected`
    /// has been empty for less than `grace_us`, else none.
    pub(super) fn hold(
        &mut self,
        slot: usize,
        pad: Option<PadState>,
        connected: bool,
        now: u64,
        grace_us: u64,
    ) -> Option<PadState> {
        let since = &mut self.missing_since[slot];
        if pad.is_some() {
            if let Some(went) = since.take() {
                tracing::info!(slot, after_ms = now.saturating_sub(went) / 1000, "input: pad back in its slot; the title never saw it go");
            }
            return pad;
        }
        if !connected || grace_us == 0 {
            *since = None;
            return None;
        }
        let went = *since.get_or_insert_with(|| {
            tracing::info!(slot, "input: pad gone; its slot stays connected, at rest, for the grace");
            now
        });
        if now.saturating_sub(went) < grace_us {
            return Some(PadState::default());
        }
        *since = None;
        tracing::info!(slot, "input: pad still gone after the grace; the title sees it disconnect");
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modules::gameinput::A;

    const G: u64 = 1_000;

    fn pressed() -> PadState {
        PadState {
            buttons: A,
            left_trigger: 0.5,
            left_x: -0.25,
            right_y: 0.75,
            ..PadState::default()
        }
    }

    #[test]
    fn a_present_pad_is_returned_unchanged_whether_connected_or_not() {
        let mut grace = Grace::default();
        assert_eq!(grace.hold(0, Some(pressed()), true, 0, G), Some(pressed()));
        assert_eq!(grace.hold(1, Some(pressed()), false, 0, G), Some(pressed()));
        assert_eq!(
            grace.hold(2, Some(PadState::default()), true, 0, 0),
            Some(PadState::default())
        );
    }

    #[test]
    fn a_connected_slot_whose_pad_vanishes_is_held_at_rest_within_the_grace() {
        let mut grace = Grace::default();
        assert_eq!(grace.hold(0, Some(pressed()), true, 100, G), Some(pressed()));
        let held = grace.hold(0, None, true, 200, G);
        assert_eq!(held, Some(PadState::default()));
        assert_eq!(held.map(|p| p.buttons & A), Some(0));
        assert_eq!(grace.hold(0, None, true, 200 + G - 1, G), Some(PadState::default()));
    }

    #[test]
    fn the_slot_is_released_once_the_grace_has_passed_since_the_pad_first_went_missing() {
        let mut grace = Grace::default();
        assert_eq!(grace.hold(0, Some(pressed()), true, 0, G), Some(pressed()));
        assert!(grace.hold(0, None, true, 500, G).is_some());
        assert!(grace.hold(0, None, true, 500 + G / 2, G).is_some());
        assert_eq!(grace.hold(0, None, true, 500 + G, G), None);
        assert_eq!(grace.hold(0, None, false, 500 + G + 1, G), None);
        assert_eq!(grace.hold(0, None, false, 500 + 10 * G, G), None);
    }

    #[test]
    fn the_slot_is_released_when_a_poll_comes_well_after_the_grace() {
        let mut grace = Grace::default();
        assert!(grace.hold(0, None, true, 0, G).is_some());
        assert_eq!(grace.hold(0, None, true, 5 * G, G), None);
    }

    #[test]
    fn a_pad_back_within_the_grace_is_its_own_and_a_later_drop_starts_a_new_grace() {
        let mut grace = Grace::default();
        let back = PadState { buttons: 0, right_trigger: 1.0, ..PadState::default() };
        assert_eq!(grace.hold(0, Some(pressed()), true, 0, G), Some(pressed()));
        assert!(grace.hold(0, None, true, 100, G).is_some());
        assert_eq!(grace.hold(0, Some(back), true, 100 + G / 2, G), Some(back));
        assert_eq!(
            grace.hold(0, None, true, 100 + G - 10, G),
            Some(PadState::default())
        );
        assert_eq!(
            grace.hold(0, None, true, 100 + G + G / 2, G),
            Some(PadState::default())
        );
        assert_eq!(grace.hold(0, None, true, 100 + 2 * G - 10, G), None);
    }

    #[test]
    fn a_slot_the_title_does_not_see_connected_never_gets_a_pad_invented() {
        let mut grace = Grace::default();
        assert_eq!(grace.hold(0, None, false, 0, G), None);
        assert_eq!(grace.hold(0, None, false, 1, G), None);
        assert_eq!(grace.hold(3, None, false, 0, G), None);
    }

    #[test]
    fn a_zero_grace_releases_the_slot_as_soon_as_its_pad_is_gone() {
        let mut grace = Grace::default();
        assert_eq!(grace.hold(0, Some(pressed()), true, 0, 0), Some(pressed()));
        assert_eq!(grace.hold(0, None, true, 1, 0), None);
        assert_eq!(grace.hold(1, None, true, 0, 0), None);
    }

    #[test]
    fn slots_keep_their_own_grace() {
        let mut grace = Grace::default();
        assert!(grace.hold(1, None, true, 0, G).is_some());
        assert_eq!(grace.hold(0, Some(pressed()), true, G / 2, G), Some(pressed()));
        assert!(grace.hold(0, None, true, G / 2, G).is_some());
        assert_eq!(grace.hold(1, None, true, G, G), None);
        assert_eq!(
            grace.hold(0, None, true, G + G / 4, G),
            Some(PadState::default())
        );
        assert_eq!(grace.hold(0, None, true, G / 2 + G, G), None);
    }

    #[test]
    fn the_grace_defaults_when_unset_or_empty() {
        assert!(DEFAULT_GRACE_US > 0);
        assert_eq!(grace_us(None), DEFAULT_GRACE_US);
        assert_eq!(grace_us(Some("")), DEFAULT_GRACE_US);
    }

    #[test]
    fn the_grace_is_read_in_milliseconds_and_zero_turns_it_off() {
        assert_eq!(grace_us(Some("0")), 0);
        assert_eq!(grace_us(Some("1500")), 1_500_000);
        assert_eq!(grace_us(Some(" 1500 ")), 1_500_000);
        assert_eq!(grace_us(Some("1500 ")), 1_500_000);
    }

    #[test]
    fn a_grace_that_is_not_a_number_falls_back_to_the_default() {
        assert_eq!(grace_us(Some("abc")), DEFAULT_GRACE_US);
        assert_eq!(grace_us(Some("-5")), DEFAULT_GRACE_US);
    }
}
