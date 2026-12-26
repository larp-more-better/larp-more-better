use super::*;
use crate::modules::gameinput::{A, B};

const D: u64 = 1_000;

fn idle() -> Option<PadState> {
    Some(PadState::default())
}

fn noisy() -> Option<PadState> {
    Some(PadState {
        left_trigger: 0.1,
        right_trigger: 0.1,
        left_x: 0.1,
        left_y: -0.1,
        right_x: 0.1,
        right_y: 0.1,
        ..PadState::default()
    })
}

fn at_threshold() -> Option<PadState> {
    Some(PadState {
        left_trigger: 0.25,
        right_trigger: 0.25,
        left_x: -0.25,
        left_y: 0.25,
        right_x: 0.25,
        right_y: -0.25,
        ..PadState::default()
    })
}

fn pressing_a() -> Option<PadState> {
    Some(PadState { buttons: A, left_x: 0.5, ..PadState::default() })
}

fn pressing_b() -> Option<PadState> {
    Some(PadState { buttons: B, right_trigger: 0.8, left_y: -0.6, ..PadState::default() })
}

fn slots(p0: Option<PadState>, p1: Option<PadState>) -> [Option<PadState>; PADS] {
    let mut pads = [None; PADS];
    pads[0] = p0;
    pads[1] = p1;
    pads
}

fn same_connections(out: &Routed, pads: &[Option<PadState>; PADS]) -> bool {
    (0..PADS).all(|i| out.pads[i].is_some() == pads[i].is_some())
}

fn play_moved_to_slot_one() -> (Follow, u64) {
    let mut follow = Follow::new(true);
    follow.route(slots(idle(), idle()), Some(0), 0, D);
    follow.route(slots(idle(), idle()), Some(0), D, D);
    let pads = slots(idle(), pressing_b());
    let out = follow.route(pads, Some(0), 3 * D, D);
    assert_eq!(out.pads[0], pads[1]);
    assert_eq!(follow.rumble_target(0), 1);
    (follow, 3 * D)
}

#[test]
fn when_off_every_poll_is_passed_through_and_rumble_stays_on_its_slot() {
    let mut follow = Follow::new(false);
    let sequence = [
        (slots(idle(), idle()), 0),
        (slots(idle(), pressing_b()), 5 * D),
        (slots(idle(), pressing_b()), 10 * D),
        (slots(pressing_a(), noisy()), 20 * D),
        (slots(None, pressing_b()), 30 * D),
    ];
    for (pads, now) in sequence {
        let out = follow.route(pads, Some(0), now, D);
        assert_eq!(out.pads, pads);
        assert_eq!(out.stop, None);
        for s in 0..PADS {
            assert_eq!(follow.rumble_target(s), s);
        }
    }
}

#[test]
fn before_the_title_names_a_pad_every_poll_is_passed_through() {
    let mut follow = Follow::new(true);
    for step in 0..10u64 {
        let pads = slots(idle(), pressing_b());
        let out = follow.route(pads, None, step * D, D);
        assert_eq!(out.pads, pads);
        assert_eq!(out.stop, None);
        for s in 0..PADS {
            assert_eq!(follow.rumble_target(s), s);
        }
    }
}

#[test]
fn which_slots_are_connected_never_changes_through_takeover_return_and_unplug() {
    let mut follow = Follow::new(true);
    let sequence = [
        (slots(idle(), idle()), 0),
        (slots(idle(), pressing_b()), 2 * D),
        (slots(idle(), pressing_b()), 3 * D),
        (slots(pressing_a(), noisy()), 4 * D),
        (slots(pressing_a(), idle()), 6 * D),
        (slots(idle(), pressing_b()), 8 * D),
        (slots(idle(), pressing_b()), 10 * D),
        (slots(idle(), None), 11 * D),
        (slots(None, pressing_b()), 13 * D),
        (slots(None, None), 15 * D),
    ];
    for (pads, now) in sequence {
        let out = follow.route(pads, Some(0), now, D);
        assert!(same_connections(&out, &pads), "connections changed at {now}: {out:?} from {pads:?}");
    }
}

#[test]
fn a_pad_plugged_in_later_is_read_as_the_titles_once_the_titles_pad_has_never_been_used() {
    let mut follow = Follow::new(true);
    let pads = slots(idle(), pressing_b());
    let out = follow.route(pads, Some(0), 0, D);
    assert_eq!(out.pads[0], pads[1]);
    assert_eq!(out.pads[1], Some(PadState::default()));
    assert_eq!(follow.rumble_target(0), 1);
}

#[test]
fn a_pad_plugged_in_later_takes_over_from_a_title_pad_that_sat_idle() {
    let mut follow = Follow::new(true);
    follow.route(slots(idle(), idle()), Some(0), 0, D);
    follow.route(slots(idle(), idle()), Some(0), 2 * D, D);
    let pads = slots(idle(), pressing_b());
    let out = follow.route(pads, Some(0), 3 * D, D);
    assert_eq!(out.pads[0], pads[1]);
    assert_eq!(out.pads[1], Some(PadState::default()));
    assert_eq!(out.pads[2], None);
    assert_eq!(out.pads[3], None);
    assert_eq!(follow.rumble_target(0), 1);
}

#[test]
fn the_pad_play_moved_to_reads_at_rest_in_its_own_slot_while_play_stays_on_it() {
    let (mut follow, t) = play_moved_to_slot_one();
    for step in 1..5u64 {
        let pads = slots(idle(), pressing_b());
        let out = follow.route(pads, Some(0), t + step * D / 2, D);
        assert_eq!(out.pads[0], pads[1]);
        assert_eq!(out.pads[1], Some(PadState::default()));
        assert_eq!(out.stop, None);
        assert_eq!(follow.rumble_target(0), 1);
    }
}

#[test]
fn the_titles_pad_keeps_play_while_it_is_being_used() {
    let mut follow = Follow::new(true);
    let t = 10 * D;
    let first = slots(pressing_a(), idle());
    assert_eq!(follow.route(first, Some(0), t, D).pads, first);
    let both = slots(pressing_a(), pressing_b());
    let out = follow.route(both, Some(0), t + D / 2, D);
    assert_eq!(out.pads, both);
    assert_eq!(out.stop, None);
    assert_eq!(follow.rumble_target(0), 0);
}

#[test]
fn the_titles_pad_keeps_play_when_idle_for_less_than_the_dwell() {
    let mut follow = Follow::new(true);
    let t = 10 * D;
    follow.route(slots(pressing_a(), idle()), Some(0), t, D);
    let pads = slots(idle(), pressing_b());
    let out = follow.route(pads, Some(0), t + D / 2, D);
    assert_eq!(out.pads, pads);
    assert_eq!(out.stop, None);
    assert_eq!(follow.rumble_target(0), 0);
}

#[test]
fn another_pad_takes_over_only_once_the_titles_pad_has_been_idle_for_the_whole_dwell() {
    let mut follow = Follow::new(true);
    let t = 10 * D;
    follow.route(slots(pressing_a(), idle()), Some(0), t, D);
    follow.route(slots(idle(), idle()), Some(0), t + 1, D);

    let early = slots(idle(), pressing_b());
    let out = follow.route(early, Some(0), t + D - 1, D);
    assert_eq!(out.pads, early);
    assert_eq!(out.stop, None);
    assert_eq!(follow.rumble_target(0), 0);

    let on_time = slots(idle(), pressing_b());
    let out = follow.route(on_time, Some(0), t + D, D);
    assert_eq!(out.pads[0], on_time[1]);
    assert_eq!(out.pads[1], Some(PadState::default()));
    assert_eq!(out.stop, Some(0));
    assert_eq!(follow.rumble_target(0), 1);
}

#[test]
fn another_pad_takes_over_well_after_the_dwell() {
    let mut follow = Follow::new(true);
    let t = 10 * D;
    follow.route(slots(pressing_a(), idle()), Some(0), t, D);
    let pads = slots(idle(), pressing_b());
    let out = follow.route(pads, Some(0), t + 7 * D, D);
    assert_eq!(out.pads[0], pads[1]);
    assert_eq!(follow.rumble_target(0), 1);
}

#[test]
fn stick_and_trigger_noise_on_another_pad_never_takes_over() {
    let mut follow = Follow::new(true);
    for step in 0..12u64 {
        let pads = slots(idle(), noisy());
        let out = follow.route(pads, Some(0), step * D, D);
        assert_eq!(out.pads, pads);
        assert_eq!(out.stop, None);
        assert_eq!(follow.rumble_target(0), 0);
    }
}

#[test]
fn another_pad_held_exactly_at_the_noise_threshold_never_takes_over() {
    let mut follow = Follow::new(true);
    for step in 0..12u64 {
        let pads = slots(idle(), at_threshold());
        let out = follow.route(pads, Some(0), step * D, D);
        assert_eq!(out.pads, pads);
        assert_eq!(follow.rumble_target(0), 0);
    }
}

#[test]
fn play_returns_to_the_titles_pad_once_the_other_has_been_idle_for_the_dwell() {
    let (mut follow, t) = play_moved_to_slot_one();
    let last_use = t + D;
    follow.route(slots(idle(), pressing_b()), Some(0), last_use, D);

    let too_soon = slots(pressing_a(), noisy());
    let out = follow.route(too_soon, Some(0), last_use + D / 2, D);
    assert_eq!(out.pads[0], too_soon[1]);
    assert_eq!(out.stop, None);
    assert_eq!(follow.rumble_target(0), 1);

    let still_soon = slots(pressing_a(), noisy());
    let out = follow.route(still_soon, Some(0), last_use + D - 1, D);
    assert_eq!(out.pads[0], still_soon[1]);
    assert_eq!(follow.rumble_target(0), 1);

    let back = slots(pressing_a(), noisy());
    let out = follow.route(back, Some(0), last_use + D, D);
    assert_eq!(out.pads[0], back[0]);
    assert_eq!(out.pads[1], back[1]);
    assert_eq!(out.stop, Some(1));
    assert_eq!(follow.rumble_target(0), 0);

    let after = slots(idle(), noisy());
    let out = follow.route(after, Some(0), last_use + 2 * D, D);
    assert_eq!(out.pads, after);
    assert_eq!(out.stop, None);
    assert_eq!(follow.rumble_target(0), 0);
}

#[test]
fn pads_pressed_in_turn_within_the_dwell_never_move_play_off_the_titles_pad() {
    let mut follow = Follow::new(true);
    let t = 10 * D;
    for step in 0..40u64 {
        let pads = if step % 2 == 0 {
            slots(pressing_a(), idle())
        } else {
            slots(idle(), pressing_b())
        };
        let out = follow.route(pads, Some(0), t + step * (D / 2), D);
        assert_eq!(out.pads, pads, "play moved at step {step}");
        assert_eq!(out.stop, None);
        assert_eq!(follow.rumble_target(0), 0);
    }
}

#[test]
fn pads_pressed_in_turn_within_the_dwell_never_move_play_off_the_pad_that_took_over() {
    let (mut follow, t) = play_moved_to_slot_one();
    for step in 1..40u64 {
        let pads = if step % 2 == 0 {
            slots(idle(), pressing_b())
        } else {
            slots(pressing_a(), idle())
        };
        let out = follow.route(pads, Some(0), t + step * (D / 2), D);
        assert_eq!(out.pads[0], pads[1], "play moved at step {step}");
        assert_eq!(out.stop, None);
        assert_eq!(follow.rumble_target(0), 1);
    }
}

#[test]
fn a_stop_is_asked_for_the_old_pad_only_on_the_poll_where_play_leaves_it() {
    let mut follow = Follow::new(true);
    assert_eq!(follow.route(slots(pressing_a(), idle()), Some(0), 0, D).stop, None);
    assert_eq!(follow.route(slots(idle(), idle()), Some(0), D / 2, D).stop, None);
    assert_eq!(follow.route(slots(idle(), pressing_b()), Some(0), D / 2 + 1, D).stop, None);

    let moved = follow.route(slots(idle(), pressing_b()), Some(0), 2 * D, D);
    assert_eq!(moved.stop, Some(0));
    assert_eq!(follow.rumble_target(0), 1);

    for step in 1..4u64 {
        let out = follow.route(slots(idle(), pressing_b()), Some(0), 2 * D + step * D, D);
        assert_eq!(out.stop, None);
    }
    for step in 1..3u64 {
        let out = follow.route(slots(idle(), idle()), Some(0), 5 * D + step * D / 4, D);
        assert_eq!(out.stop, None);
    }

    let back = follow.route(slots(pressing_a(), idle()), Some(0), 7 * D, D);
    assert_eq!(back.stop, Some(1));
    assert_eq!(follow.rumble_target(0), 0);

    let steady = follow.route(slots(pressing_a(), idle()), Some(0), 8 * D, D);
    assert_eq!(steady.stop, None);
}

#[test]
fn when_the_pad_play_is_on_is_unplugged_play_returns_to_the_titles_pad_at_once() {
    let (mut follow, t) = play_moved_to_slot_one();
    let pads = slots(noisy(), None);
    let out = follow.route(pads, Some(0), t + 1, D);
    assert_eq!(out.pads[0], pads[0]);
    assert_eq!(out.pads[1], None);
    assert_eq!(out.stop, None);
    assert_eq!(follow.rumble_target(0), 0);
}

#[test]
fn when_the_title_names_the_pad_play_is_on_everything_is_passed_through() {
    let (mut follow, t) = play_moved_to_slot_one();
    let pads = slots(noisy(), pressing_b());
    let out = follow.route(pads, Some(1), t + 1, D);
    assert_eq!(out.pads, pads);
    assert_eq!(follow.rumble_target(1), 1);
}

#[test]
fn rumble_for_slots_the_title_does_not_read_stays_on_those_slots() {
    let mut follow = Follow::new(true);
    follow.route(slots(idle(), idle()), Some(0), 0, D);
    let mut pads = slots(idle(), pressing_b());
    pads[2] = noisy();
    let out = follow.route(pads, Some(0), 3 * D, D);
    assert_eq!(follow.rumble_target(0), 1);
    for s in 1..PADS {
        assert_eq!(follow.rumble_target(s), s);
    }
    assert_eq!(out.pads[2], pads[2]);
    assert_eq!(out.pads[3], None);
}

#[test]
fn an_empty_title_slot_is_left_empty_and_nothing_is_handed_out() {
    let mut follow = Follow::new(true);
    for step in 0..8u64 {
        let pads = slots(None, pressing_b());
        let out = follow.route(pads, Some(0), step * D, D);
        assert_eq!(out.pads, pads);
        assert_eq!(out.pads[0], None);
    }
}

#[test]
fn the_same_polls_give_the_same_results() {
    let sequence = [
        (slots(idle(), idle()), Some(0), 0),
        (slots(idle(), pressing_b()), Some(0), 2 * D),
        (slots(pressing_a(), noisy()), Some(0), 2 * D + D / 2),
        (slots(pressing_a(), idle()), Some(0), 5 * D),
        (slots(idle(), pressing_b()), Some(0), 9 * D),
        (slots(idle(), None), Some(0), 10 * D),
        (slots(noisy(), pressing_b()), Some(1), 11 * D),
    ];
    let run = || {
        let mut follow = Follow::new(true);
        sequence
            .iter()
            .map(|&(pads, read, now)| {
                let out = follow.route(pads, read, now, D);
                let rumble: Vec<usize> = (0..PADS).map(|s| follow.rumble_target(s)).collect();
                (out, rumble)
            })
            .collect::<Vec<_>>()
    };
    let first = run();
    let second = run();
    assert_eq!(first, second);
    assert!(first
        .iter()
        .zip(sequence.iter())
        .any(|((out, _), (pads, _, _))| out.pads != *pads));
}

const SLOT_WINDOW: u64 = 500;
const SLOT_NOW: u64 = 10_000;

#[test]
fn one_recently_read_slot_is_chosen_when_there_was_no_answer_before() {
    let read_at = [None, None, Some(SLOT_NOW - 10), None];
    assert_eq!(slot_read(&read_at, None, SLOT_NOW, SLOT_WINDOW), Some(2));
}

#[test]
fn one_recently_read_slot_replaces_a_different_earlier_answer() {
    let read_at = [None, None, Some(SLOT_NOW - 10), None];
    assert_eq!(slot_read(&read_at, Some(0), SLOT_NOW, SLOT_WINDOW), Some(2));
}

#[test]
fn one_recently_read_slot_wins_over_slots_read_long_ago() {
    let read_at = [
        Some(SLOT_NOW - 5 * SLOT_WINDOW),
        Some(SLOT_NOW - SLOT_WINDOW),
        None,
        Some(SLOT_NOW),
    ];
    assert_eq!(slot_read(&read_at, Some(1), SLOT_NOW, SLOT_WINDOW), Some(3));
}

#[test]
fn two_recently_read_slots_give_no_slot_even_with_an_earlier_answer() {
    let read_at = [Some(SLOT_NOW - 10), Some(SLOT_NOW - 20), None, None];
    assert_eq!(slot_read(&read_at, Some(0), SLOT_NOW, SLOT_WINDOW), None);
}

#[test]
fn all_slots_read_recently_give_no_slot() {
    let read_at = [
        Some(SLOT_NOW),
        Some(SLOT_NOW - 1),
        Some(SLOT_NOW - 2),
        Some(SLOT_NOW - 3),
    ];
    assert_eq!(slot_read(&read_at, Some(3), SLOT_NOW, SLOT_WINDOW), None);
}

#[test]
fn two_recently_read_slots_give_no_slot_when_there_was_no_answer_before() {
    let read_at = [None, Some(SLOT_NOW - 1), None, Some(SLOT_NOW - 2)];
    assert_eq!(slot_read(&read_at, None, SLOT_NOW, SLOT_WINDOW), None);
}

#[test]
fn no_slot_ever_read_keeps_the_earlier_answer() {
    let read_at = [None; PADS];
    assert_eq!(slot_read(&read_at, Some(3), SLOT_NOW, SLOT_WINDOW), Some(3));
}

#[test]
fn no_slot_ever_read_keeps_no_answer() {
    let read_at = [None; PADS];
    assert_eq!(slot_read(&read_at, None, SLOT_NOW, SLOT_WINDOW), None);
}

#[test]
fn slots_read_only_long_ago_keep_the_earlier_answer() {
    let read_at = [
        Some(SLOT_NOW - SLOT_WINDOW),
        Some(SLOT_NOW - 2 * SLOT_WINDOW),
        None,
        Some(0),
    ];
    assert_eq!(slot_read(&read_at, Some(2), SLOT_NOW, SLOT_WINDOW), Some(2));
}

#[test]
fn slots_read_only_long_ago_keep_no_answer() {
    let read_at = [Some(SLOT_NOW - SLOT_WINDOW), None, Some(0), None];
    assert_eq!(slot_read(&read_at, None, SLOT_NOW, SLOT_WINDOW), None);
}

#[test]
fn slot_read_exactly_one_window_ago_does_not_count() {
    let read_at = [None, Some(SLOT_NOW - SLOT_WINDOW), None, None];
    assert_eq!(slot_read(&read_at, Some(3), SLOT_NOW, SLOT_WINDOW), Some(3));
}

#[test]
fn slot_read_just_under_one_window_ago_counts() {
    let read_at = [None, Some(SLOT_NOW - SLOT_WINDOW + 1), None, None];
    assert_eq!(slot_read(&read_at, Some(3), SLOT_NOW, SLOT_WINDOW), Some(1));
}

#[test]
fn slot_at_the_window_edge_does_not_make_a_second_counting_slot() {
    let read_at = [
        None,
        Some(SLOT_NOW - SLOT_WINDOW),
        Some(SLOT_NOW - SLOT_WINDOW + 1),
        None,
    ];
    assert_eq!(slot_read(&read_at, Some(0), SLOT_NOW, SLOT_WINDOW), Some(2));
}

#[test]
fn slot_read_after_now_counts_as_read_just_now() {
    let read_at = [None, None, Some(SLOT_NOW + 5), None];
    assert_eq!(slot_read(&read_at, Some(0), SLOT_NOW, SLOT_WINDOW), Some(2));
}

#[test]
fn slot_read_far_after_now_still_counts_as_read_just_now() {
    let read_at = [None, None, None, Some(SLOT_NOW + 10 * SLOT_WINDOW)];
    assert_eq!(slot_read(&read_at, Some(1), SLOT_NOW, SLOT_WINDOW), Some(3));
}

#[test]
fn slot_read_after_now_plus_a_recent_slot_give_no_slot() {
    let read_at = [Some(SLOT_NOW - 10), None, Some(SLOT_NOW + 5), None];
    assert_eq!(slot_read(&read_at, Some(0), SLOT_NOW, SLOT_WINDOW), None);
}

#[test]
fn slot_read_after_a_now_near_zero_counts_as_read_just_now() {
    let read_at = [None, Some(3), None, None];
    assert_eq!(slot_read(&read_at, None, 1, SLOT_WINDOW), Some(1));
}
