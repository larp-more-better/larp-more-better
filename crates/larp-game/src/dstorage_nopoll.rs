//! Default-off `W5-DSTORAGE-NOPOLL` backoff definitions (`78c7b21`):
//! bounded spin -> yield -> `Sleep(1)` replacing `fiDeviceDirectStorage` poll sleep.

use crate::subrender::Site;

pub const NOPOLL_OPT: &str = "W5-DSTORAGE-NOPOLL";

/// `fiDeviceDirectStorage` wait (`0xE8960`, vtable `0x62FC550` slot 0x248).
pub const NOPOLL_LOOP: Site = Site {
    rva: 0xE_896C,
    old: &[
        0x80, 0x7E, 0x78, 0x01, 0x75, 0x16, 0x83, 0x7E, 0x64, 0x00, 0x74, 0x1C, 0x48, 0x8B, 0x4E,
        0x30, 0x31, 0xD2, 0x48, 0x8B, 0x01, 0xFF, 0x50, 0x18, 0x84, 0xC0, 0x75, 0x0C, 0xB9, 0x01,
        0x00, 0x00, 0x00, 0xE8, 0x0E, 0x63, 0x84, 0x00, 0xEB, 0xD8,
    ],
};

pub const NOPOLL_CALL: usize = 0xE_898D;
pub const NOPOLL_CALL_BYTES: [u8; 5] = [0xE8, 0x0E, 0x63, 0x84, 0x00];

pub const SLEEP_THUNK: Site = Site {
    rva: 0x92_ECA0,
    old: &[0x48, 0xFF, 0x25, 0xF1, 0x4E, 0xE6, 0x05],
};

pub const SPIN_NS: u64 = 20_000;
pub const YIELD_NS: u64 = 500_000;
pub const EPISODE_GAP_NS: u64 = 1_000_000;
pub const SPIN_PAUSES: u32 = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wait {
    Spin(u32),
    Yield,
    Sleep,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Backoff {
    start: u64,
    last: u64,
    live: bool,
}

impl Backoff {
    pub const fn new() -> Self {
        Self { start: 0, last: 0, live: false }
    }

    pub fn next(&mut self, now: u64) -> Wait {
        if self.live && now < self.last {
            return Wait::Sleep;
        }
        if !self.live || now - self.last > EPISODE_GAP_NS {
            self.start = now;
            self.live = true;
        }
        match now - self.start {
            e if e < SPIN_NS => Wait::Spin(SPIN_PAUSES),
            e if e < YIELD_NS => Wait::Yield,
            _ => Wait::Sleep,
        }
    }

    pub fn returned(&mut self, now: u64) {
        self.last = now;
    }
}

pub fn verified(read: impl Fn(usize, usize) -> Option<Vec<u8>>, checks: &[Site]) -> Result<(), usize> {
    for s in checks {
        if read(s.rva, s.old.len()).as_deref() != Some(s.old) {
            return Err(s.rva);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_progresses_spin_yield_sleep_and_resets_after_gap() {
        let mut b = Backoff::new();
        assert_eq!(b.next(1_000), Wait::Spin(SPIN_PAUSES));
        b.returned(1_100);
        assert_eq!(b.next(25_000), Wait::Yield);
        b.returned(25_100);
        assert_eq!(b.next(600_000), Wait::Sleep);
        b.returned(1_600_000);
        // After gap > EPISODE_GAP_NS, starts fresh episode.
        assert_eq!(b.next(3_000_000), Wait::Spin(SPIN_PAUSES));
    }
}
