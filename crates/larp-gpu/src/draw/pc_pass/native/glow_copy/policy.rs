// SPDX-License-Identifier: GPL-3.0-or-later
//! The three read-only sources in Cobalt's room_light::COPIED order.
pub(super) const ENTRIES: [u32; 3] = [50, 41, 55];

pub(super) fn selected([window, small, large]: [bool; 3]) -> bool {
    window || (small && large)
}

pub(super) fn accepts(entry: u32, va: u64, bytes: u32) -> bool {
    va != 0
        && va.is_multiple_of(4)
        && bytes.is_multiple_of(4)
        && va.checked_add(u64::from(bytes)).is_some()
        && match entry {
            41 => bytes == 16,
            50 | 55 => (1000..=4096).contains(&bytes),
            _ => false,
        }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn select_window_or_both_glow_entries() {
        assert_eq!(ENTRIES, [50, 41, 55]);
        for i in 0..8 {
            assert_eq!(
                selected([i & 1 != 0, i & 2 != 0, i & 4 != 0]),
                matches!(i, 1 | 3 | 5 | 6 | 7)
            );
        }
    }

    #[test]
    fn exact_entry_address_and_extent() {
        assert!(accepts(41, 4, 16));
        assert!(!accepts(41, 4, 20));
        for entry in [50, 55] {
            assert!(accepts(entry, 4, 1000));
            assert!(accepts(entry, 4, 4096));
            for bytes in [996, 1001, 4100] {
                assert!(!accepts(entry, 4, bytes));
            }
            for va in [0, 3, u64::MAX - 3] {
                assert!(!accepts(entry, va, 1024));
            }
        }
        assert!(!accepts(51, 4, 1024));
    }
}
