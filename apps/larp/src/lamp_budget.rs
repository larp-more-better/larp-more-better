// SPDX-License-Identifier: GPL-3.0-or-later
//! Shared by the native city's join and the existing LMB distant lamp pass.
//! Ported from diesel/Cobalt a47d90d, engine/lamps.rs.
use std::sync::atomic::{
    AtomicBool, AtomicUsize,
    Ordering::{Acquire, Relaxed, Release},
};

pub(crate) const PLACES: usize = 384;
pub(crate) const SPARE: usize = 40;
pub(crate) const LISTED: usize = 0x88c_d814;
pub(crate) static ACTIVE: AtomicBool = AtomicBool::new(false);
// Do not suppress the original globe pass if the city join never runs
// or its backing storage is unavailable at startup.
const UNKNOWN: usize = usize::MAX;
static OTHERS: AtomicUsize = AtomicUsize::new(UNKNOWN);
static OURS: AtomicUsize = AtomicUsize::new(0);

pub(super) fn begin() -> bool {
    if !ACTIVE.load(Acquire) || OTHERS.load(Acquire) == UNKNOWN {
        return false;
    }
    OURS.store(0, Release);
    true
}

pub(super) fn added(before: usize, after: usize) {
    if after <= PLACES {
        OURS.store(after.saturating_sub(before), Release);
    }
}

fn needed(previous: usize, demand: usize) -> usize {
    demand
        .max(previous.min(PLACES).saturating_sub(1))
        .min(PLACES)
}

#[allow(
    dead_code,
    reason = "The hosted CLI shares the globe pass but has no native city join"
)]
pub(crate) fn joined(before: usize, valid: usize) {
    let own = OURS.swap(0, Acquire).min(before);
    let next = needed(OTHERS.load(Relaxed), before - own + valid);
    OTHERS.store(next, Release);
}

#[allow(
    dead_code,
    reason = "The hosted CLI shares the globe pass but has no native city join"
)]
pub(crate) fn uncertain() {
    // Keep the last good demand estimate on a rejected read. Resetting it
    // to 384 here would blank distant globes for over forty frames.
    OURS.store(0, Release);
}

fn available(before: usize, others: usize) -> usize {
    // Also honor the known load now if it already exceeds the estimate.
    (PLACES - SPARE).saturating_sub(others.max(before))
}

pub(crate) fn room(before: usize) -> usize {
    available(before, OTHERS.load(Acquire))
}

pub(super) fn approach(
    reach: &mut f32,
    mut distances: impl ExactSizeIterator<Item = f32>,
    room: usize,
    end: f32,
) {
    let target = distances.nth(room * 4 / 5).unwrap_or(end).min(end);
    *reach += (target - *reach) * 0.08;
}

pub(super) fn fade(reach: f32, distance: f32, end: f32) -> f32 {
    if reach > end - 1.0 {
        return 1.0;
    }
    let x = ((reach - distance) / (reach * 0.3).max(1.0)).clamp(0.0, 1.0);
    x * x * (3.0 - 2.0 * x)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reserve_and_hysteresis() {
        assert_eq!(available(0, 0), 344);
        assert_eq!(available(330, 100), 14);
        assert_eq!(available(100, 330), 14);
        assert_eq!(available(350, 10), 0);
        assert_eq!(available(0, 384), 0);
        assert_eq!(needed(UNKNOWN, 300), PLACES - 1);
        assert_eq!(needed(100, 300), 300);
        assert_eq!(needed(300, 100), 299);
        assert_eq!(needed(0, 0), 0);
        assert_eq!(needed(384, 500), 384);
    }
    #[test]
    fn distant_cutoff_moves_smoothly_at_eighty_percent() {
        let mut reach = 0.0;
        approach(&mut reach, (0..200).map(|d| d as f32), 100, 850.);
        assert!((reach - 6.4).abs() < 0.0001);
        assert_eq!(fade(100., 100., 850.), 0.);
        assert_eq!(fade(100., 65., 850.), 1.);
        assert!((fade(100., 85., 850.) - 0.5).abs() < 0.0001);
        assert_eq!(fade(850., 840., 850.), 1.);
        approach(&mut reach, (0..80).map(|d| d as f32), 100, 850.);
        assert!(reach > 70.0);
    }
}
