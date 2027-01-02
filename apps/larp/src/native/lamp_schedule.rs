// SPDX-License-Identifier: GPL-3.0-or-later
//! Local shadow priority and map placement adapted from diesel/Cobalt a47d90d,
//! crates/hustler-pc/src/engine/lamp_maps.rs (https://git.gtahub.st/diesel/cobalt).
//! The game still chooses the budget and creates all maps. Only its requesting
//! rows move. A light absent from the request list is never synthesized.

use std::mem::MaybeUninit;

pub(super) const SLOTS: usize = 20;
pub(super) const MAX_ROWS: usize = 384;
const RESERVED: usize = 4;
const PATIENCE: u8 = 30;
const REQUEST: u32 = 0x806;
pub(super) const CACHED: u32 = 0x400;

// Keep every byte of the original 32-byte record, including unused payload.
#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct Candidate {
    prefix: [MaybeUninit<u8>; 8],
    flags: u32,
    payload: [MaybeUninit<u8>; 12],
    id: u64,
}

const _: () = {
    assert!(size_of::<Candidate>() == 32);
    assert!(std::mem::offset_of!(Candidate, flags) == 8);
    assert!(std::mem::offset_of!(Candidate, id) == 24);
};

pub(super) fn selected_ids(rows: &[Candidate], budget: usize) -> [u64; SLOTS] {
    let mut ids = [0; SLOTS];
    let requests = rows.iter().filter(|row| row.flags & REQUEST != 0);
    for (id, row) in ids.iter_mut().take(budget).zip(requests) {
        *id = row.id;
    }
    ids
}

#[derive(Default, Debug)]
pub(super) struct Changes {
    pub wanted: usize,
    pub familiar: usize,
    pub deferred: usize,
    pub reordered: usize,
    pub returned: usize,
    pub tail: usize,
    pub unrequested: usize,
    pub absent: usize,
    pub aged: usize,
    pub ambiguous: bool,
}

struct Request {
    row: Candidate,
    rank: usize,
    slot: usize,
    first: bool,
    wait: u8,
}

pub(super) struct Schedule {
    waits: Vec<(u64, u8)>,
    positions: Vec<usize>,
    requests: Vec<Request>,
    history: [[u64; SLOTS]; 2],
}

impl Default for Schedule {
    fn default() -> Self {
        // Allocate once during installation. Both sorts below run in place.
        Self {
            waits: Vec::with_capacity(MAX_ROWS),
            positions: Vec::with_capacity(MAX_ROWS),
            requests: Vec::with_capacity(MAX_ROWS),
            history: [[0; SLOTS]; 2],
        }
    }
}

impl Schedule {
    pub(super) fn reset(&mut self) {
        self.waits.clear();
        self.history = [[0; SLOTS]; 2];
    }

    pub(super) fn update(
        &mut self,
        rows: &mut [Candidate],
        budget: usize,
        owners: &[u64; SLOTS],
        fresh: &[u64; SLOTS],
    ) -> Changes {
        let mut stats = Changes::default();
        self.positions.clear();
        self.requests.clear();
        if !(1..=SLOTS).contains(&budget) || rows.len() > MAX_ROWS {
            self.reset();
            stats.ambiguous = true;
            return stats;
        }

        // Validate the entire eligible list before altering even one row.
        let mut matched = [false; SLOTS];
        for (i, row) in rows.iter().enumerate() {
            if row.flags & REQUEST == 0 {
                continue;
            }
            let rank = stats.wanted;
            stats.wanted += 1;
            let id = row.id;
            let slot = owners.iter().position(|&old| old == id).unwrap_or(SLOTS);
            if id == 0 || (slot != SLOTS && (matched[slot] || owners[slot + 1..].contains(&id))) {
                stats.ambiguous = true;
                continue;
            }
            if slot != SLOTS {
                matched[slot] = true;
                stats.familiar += 1;
                stats.tail += usize::from(rank >= budget + RESERVED);
            }
            self.positions.push(i);
            self.requests.push(Request {
                row: *row,
                rank,
                slot,
                first: false,
                wait: 0,
            });
        }
        // Merge the previous waits by lamp ID. A duplicate anywhere in the
        // request list invalidates the whole decision, even beyond the cutoff.
        self.requests.sort_unstable_by_key(|r| r.row.id);
        if stats.ambiguous || self.requests.windows(2).any(|p| p[0].row.id == p[1].row.id) {
            self.reset();
            stats.ambiguous = true;
            return stats;
        }
        for (&id, seen) in owners.iter().zip(matched) {
            if id != 0 && !seen {
                if rows.iter().any(|r| r.id == id) {
                    stats.unrequested += 1;
                } else {
                    stats.absent += 1;
                }
            }
        }
        // A one-turn gap in fresh owners is a diagnostic, not proof of a flash.
        stats.returned = fresh
            .iter()
            .filter(|&&id| {
                id != 0 && !self.history[0].contains(&id) && self.history[1].contains(&id)
            })
            .count();
        self.history[1] = self.history[0];
        self.history[0] = *fresh;

        // Cobalt's mapkeep policy. The engine can reserve up to four slots.
        // On the 31st consecutive request a waiting lamp shares first priority
        // with returning fresh owners. Ties follow the game's original rank.
        if stats.wanted > budget.saturating_sub(RESERVED) {
            let mut previous = self.waits.iter().peekable();
            for entry in &mut self.requests {
                if entry.row.flags & CACHED != 0 {
                    continue;
                }
                let id = entry.row.id;
                while previous.peek().is_some_and(|p| p.0 < id) {
                    previous.next();
                }
                let age = previous.next_if(|p| p.0 == id).map_or(0, |p| p.1);
                if fresh.contains(&id) || age >= PATIENCE {
                    entry.first = true;
                    stats.aged += usize::from(age >= PATIENCE);
                } else {
                    entry.wait = age + 1;
                }
            }
        }
        self.waits.clear();
        for r in &self.requests {
            if r.wait != 0 {
                self.waits.push((r.row.id, r.wait));
            }
        }

        // Explicit rank makes this a stable partition without scratch allocation.
        self.requests.sort_unstable_by_key(|r| (!r.first, r.rank));
        let admitted = &mut self.requests[..budget.min(stats.wanted)];
        stats.deferred = admitted.iter().filter(|r| r.rank >= budget).count();
        // Cobalt's mapplace policy. Keep fresh requests ahead of cached ones.
        // Within each class retain previous map order, then newcomers in rank order.
        let key = |r: &Request| (r.row.flags & CACHED != 0, r.slot);
        for k in 1..admitted.len() {
            let mut j = k;
            while j > 0 && key(&admitted[j - 1]) > key(&admitted[j]) {
                admitted.swap(j - 1, j);
                stats.reordered += 1;
                j -= 1;
            }
        }
        for (&pos, entry) in self.positions.iter().zip(&self.requests) {
            rows[pos] = entry.row;
        }
        stats
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lamp(id: u64, flags: u32) -> Candidate {
        Candidate {
            prefix: [MaybeUninit::uninit(); 8],
            flags,
            payload: [MaybeUninit::uninit(); 12],
            id,
        }
    }

    #[test]
    fn fresh_owners_move_up_from_the_tail_without_moving_non_requests() {
        let mut rows = std::array::from_fn::<_, 31, _>(|i| lamp(i as u64 + 1, 2));
        rows[1].flags = 0;
        let mut owners = [0; SLOTS];
        owners[..2].copy_from_slice(&[31, 30]);
        let result = Schedule::default().update(&mut rows, 16, &owners, &owners);
        assert!(!result.ambiguous);
        assert_eq!(result.tail, 2);
        assert_eq!(result.deferred, 2);
        assert_eq!((rows[0].id, rows[1].id, rows[2].id), (31, 2, 30));
        assert_eq!(rows[1].flags, 0);
        let selected = selected_ids(&rows, 16);
        assert_eq!(&selected[..2], &[31, 30]);
        assert_eq!(selected[16..], [0; 4]);
    }

    #[test]
    fn a_waiting_request_shares_priority_after_thirty_sorts() {
        let mut schedule = Schedule::default();
        let mut owners = [0; SLOTS];
        owners[0] = 2;
        for i in 0..=PATIENCE {
            let mut rows = [lamp(1, 2), lamp(2, 2)];
            let result = schedule.update(&mut rows, 1, &owners, &owners);
            let aged = i == PATIENCE;
            assert_eq!(result.aged, usize::from(aged));
            assert_eq!(rows[0].id, if aged { 1 } else { 2 });
        }
    }

    #[test]
    fn duplicate_requests_invalid_budget_and_duplicate_owners_fail_open() {
        let mut schedule = Schedule::default();
        let mut owners = [0; SLOTS];
        owners[0] = 3;
        let mut rows = [lamp(1, 2), lamp(3, 2), lamp(1, 2)];
        assert!(schedule.update(&mut rows, 1, &owners, &owners).ambiguous);
        assert_eq!(rows.map(|r| r.id), [1, 3, 1]);
        rows[2].id = 2;
        assert!(schedule.update(&mut rows, 0, &owners, &owners).ambiguous);
        assert!(
            schedule
                .update(&mut rows, SLOTS + 1, &owners, &owners)
                .ambiguous
        );
        owners[1] = 3;
        assert!(schedule.update(&mut rows, 1, &owners, &owners).ambiguous);
        assert_eq!(rows.map(|r| r.id), [1, 3, 2]);
    }
}
