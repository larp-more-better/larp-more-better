//! `LARP_PAD_FOLLOWS_USE` (on unless `0`): the title reads one pad, the one
//! it named, and keeps it while it stays connected, so a pad plugged in
//! later is never read. When another pad is in use and the title's has been
//! idle for a while, the pad in use is handed out as the title's, and the
//! title's motor rumble goes to it.
use super::{PADS, PadState};

/// How long the pad play is on must be idle before another takes over, in
/// microseconds.
pub(super) const DWELL_US: u64 = 1_000_000;

/// One poll's pads as the title is to see them.
#[derive(Debug, PartialEq)]
pub(super) struct Routed {
    pub(super) pads: [Option<PadState>; PADS],
    /// A host slot whose motors must be stopped now: play just left it.
    pub(super) stop: Option<usize>,
}

pub(super) struct Follow {
    enabled: bool,
    /// Per host slot: when its pad was last in use; `None` while it never
    /// was since it connected.
    used: [Option<u64>; PADS],
    /// The slot the title reads, as last routed.
    read: Option<usize>,
    /// The host slot play is on while it is not the title's own.
    on: Option<usize>,
}

impl Follow {
    pub(super) fn new(enabled: bool) -> Follow {
        Follow { enabled, used: [None; PADS], read: None, on: None }
    }

    fn idle_for(&self, slot: usize, now: u64) -> u64 {
        self.used[slot].map_or(u64::MAX, |at| now.saturating_sub(at))
    }

    /// `pads`: each host slot's pad now. `read`: the pad slot the title last
    /// named in a reading call (`None` before it names one). `now` and
    /// `dwell` in microseconds.
    pub(super) fn route(
        &mut self,
        pads: [Option<PadState>; PADS],
        read: Option<usize>,
        now: u64,
        dwell: u64,
    ) -> Routed {
        let unchanged = Routed { pads, stop: None };
        if !self.enabled {
            return unchanged;
        }
        for (used, pad) in self.used.iter_mut().zip(&pads) {
            match pad {
                None => *used = None,
                Some(p) if p.pressed() => *used = Some(now),
                Some(_) => {}
            }
        }
        self.read = read.filter(|&r| r < PADS);
        let Some(read) = self.read else {
            self.on = None;
            return unchanged;
        };
        if (pads[read].is_none() || self.on.is_some_and(|on| on == read || pads[on].is_none()))
            && let Some(on) = self.on.take()
        {
            tracing::info!(slot = read, from = on, "input: play is back on the title's own pad");
        }
        if pads[read].is_none() {
            return unchanged;
        }
        let current = self.on.unwrap_or(read);
        let mut stop = None;
        if self.idle_for(current, now) >= dwell
            && let Some(next) = (0..PADS)
                .filter(|&i| i != current)
                .find(|&i| pads[i].is_some_and(|p| p.pressed()))
        {
            stop = Some(current);
            self.on = (next != read).then_some(next);
            tracing::info!(
                title_slot = read,
                from = current,
                to = next,
                "input: play moved to the pad in use (LARP_PAD_FOLLOWS_USE)"
            );
        }
        let mut out = pads;
        if let Some(on) = self.on {
            out[read] = pads[on];
            out[on] = Some(PadState::default());
        }
        Routed { pads: out, stop }
    }

    /// The host slot that the title's rumble on its device `slot` goes to.
    pub(super) fn rumble_target(&self, slot: usize) -> usize {
        match self.on {
            Some(on) if self.read == Some(slot) => on,
            _ => slot,
        }
    }
}

/// The one pad slot the title reads: `read_at` holds when it last named
/// each slot, `before` the answer last time. A slot named less than
/// `window` ago counts; `None` while several count; `before` while none does.
pub(super) fn slot_read(
    read_at: &[Option<u64>; PADS],
    before: Option<usize>,
    now: u64,
    window: u64,
) -> Option<usize> {
    let mut named = (0..PADS).filter(|&i| read_at[i].is_some_and(|at| now.saturating_sub(at) < window));
    match (named.next(), named.next()) {
        (Some(one), None) => Some(one),
        (None, _) => before,
        (Some(_), Some(_)) => None,
    }
}

#[cfg(test)]
#[path = "follow_tests.rs"]
mod tests;
