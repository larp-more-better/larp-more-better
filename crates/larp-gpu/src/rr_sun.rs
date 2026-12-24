use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use larp_shader::emit::RrRaw;
use larp_shader::emit::sites::sun_shadows::{self, RR_ON, USER_SUN_RR, USER_SUN_SEED};

use crate::rrraw::Settle;

struct Latch {
    rr_until: AtomicU64,
    upscales: AtomicU32,
}

impl Latch {
    const fn new() -> Self {
        Self { rr_until: AtomicU64::new(0), upscales: AtomicU32::new(0) }
    }

    fn upscaled(&self, frame: u64, by_rr: bool) {
        self.upscales.fetch_add(1, Ordering::Relaxed);
        self.rr_until.store(if by_rr { frame.saturating_add(2) } else { 0 }, Ordering::Relaxed);
    }

    fn word(&self, kind: u32, frame: u64, enabled: bool) -> Option<u32> {
        let taken = enabled && frame < self.rr_until.load(Ordering::Relaxed);
        let upscales = self.upscales.load(Ordering::Relaxed);
        match kind {
            USER_SUN_RR => Some(if taken { RR_ON } else { 0 }),
            USER_SUN_SEED => Some(upscales),
            RrRaw::DRAW_SHIFT => Some(if taken { RrRaw::draw_shift(upscales / RrRaw::DRAW_LEAVES) } else { 0 }),
            _ => None,
        }
    }
}

static LATCH: Latch = Latch::new();

pub(crate) fn upscaled(by_rr: bool) {
    LATCH.upscaled(crate::frame::current(), by_rr);
}

pub(crate) fn word(kind: u32) -> Option<u32> {
    let enabled = match kind {
        RrRaw::DRAW_SHIFT => crate::rrraw::settled() != Settle::Off,
        _ => sun_shadows::settings().rr,
    };
    LATCH.word(kind, crate::frame::current(), enabled)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_word_holds_for_the_frame_after_an_rr_upscale_only() {
        let l = Latch::new();
        assert_eq!(l.word(USER_SUN_RR, 0, true), Some(0));
        l.upscaled(10, true);
        assert_eq!(l.word(USER_SUN_RR, 10, true), Some(RR_ON));
        assert_eq!(l.word(USER_SUN_RR, 11, true), Some(RR_ON));
        assert_eq!(l.word(USER_SUN_RR, 12, true), Some(0));
        assert_eq!(l.word(USER_SUN_RR, 11, false), Some(0));
        l.upscaled(11, false);
        assert_eq!(l.word(USER_SUN_RR, 11, true), Some(0));
    }

    #[test]
    fn the_seed_counts_upscales_and_other_kinds_are_not_ours() {
        let l = Latch::new();
        assert_eq!(l.word(USER_SUN_SEED, 0, true), Some(0));
        l.upscaled(1, true);
        l.upscaled(2, false);
        assert_eq!(l.word(USER_SUN_SEED, 2, false), Some(2));
        assert_eq!(l.word(larp_shader::emit::USER_ZERO, 2, true), None);
        assert_eq!(l.word(RrRaw::DRAW_SHIFT + 1, 2, true), None);
    }

    #[test]
    fn the_draw_moves_once_per_turn_of_the_leaves_and_only_under_rr() {
        let l = Latch::new();
        let shift = |frame, enabled| l.word(RrRaw::DRAW_SHIFT, frame, enabled).unwrap();
        assert_eq!(shift(0, true), 0);
        let mut turns = Vec::new();
        for frame in 1..=4 * u64::from(RrRaw::DRAW_LEAVES) {
            l.upscaled(frame, true);
            turns.push(shift(frame, true));
            assert_eq!(shift(frame, false), 0, "{frame}");
        }
        let changes: Vec<usize> = (1..turns.len()).filter(|&n| turns[n] != turns[n - 1]).collect();
        assert_eq!(changes, [7, 15, 23, 31]);
        l.upscaled(33, false);
        assert_eq!(shift(33, true), 0);
    }
}
