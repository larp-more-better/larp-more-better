//! Global player unlock rarity data for the 54 base achievements.
//!
//! Each entry in [`GLOBAL_RARITY_BP`] is the mean of two public trophy/achievement
//! figures — Xbox (TrueAchievements) and PS5 (PSNProfiles), snapshot 2026-12-18 —
//! stored in basis points (hundredths of a percent, e.g. `3543` = `35.4%`).
//!
//! Adapted from Darner (`TrustNo1/Darner`, GPL-3.0-or-later,
//! `crates/darner-hle/src/achievements/rarity.rs`).

use super::catalog::BASE_COUNT;

/// Share of players who have unlocked each base achievement (index = `id - 1`),
/// in hundredths of a percent (`1..=9999`).
#[rustfmt::skip]
pub const GLOBAL_RARITY_BP: [u16; BASE_COUNT as usize] = [
    9952, 8434, 7269, 3543, 1875, 1660, 7989, 3559, 2424, 2137,
    2106, 1823,   63,  107,  497,  565,  294,  650, 4967, 1132,
    3349, 2635, 2714,  597, 1292, 2219,  674,  778,  191,  178,
     110, 4121, 1167, 7175,  835,  860,  634, 1893,  688, 1187,
     570, 1531,  994, 2178, 5102, 2948,  965,  970, 3591,  682,
    2603, 4673, 2541, 2369,
];

/// Returns the global player unlock share in basis points (`0.01%` units) for a
/// base achievement ID (`1..=54`), or `0` when no public rarity figure applies
/// (e.g. synthetic completionist `PLATINUM_ID` or custom/unlisted IDs).
pub const fn global_rarity_bp(id: u32) -> u16 {
    if id >= 1 && id <= BASE_COUNT {
        GLOBAL_RARITY_BP[(id - 1) as usize]
    } else {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::achievements::catalog::PLATINUM_ID;
    use larp_ingame_ui::achievements::RARE_THRESHOLD_BP;

    #[test]
    fn all_base_ids_have_valid_nonzero_shares() {
        for id in 1..=BASE_COUNT {
            let bp = global_rarity_bp(id);
            assert!(bp > 0 && bp < 10_000, "id {id} had out-of-range bp {bp}");
        }
        assert_eq!(global_rarity_bp(0), 0);
        assert_eq!(global_rarity_bp(BASE_COUNT + 1), 0);
        assert_eq!(global_rarity_bp(PLATINUM_ID), 0);
    }

    #[test]
    fn rare_threshold_classifies_expected_achievements() {
        // ID 1 (opening milestone: 99.5%) is common; ID 13 (100% completion: 0.6%) is rare.
        assert!(global_rarity_bp(1) >= RARE_THRESHOLD_BP);
        assert!(global_rarity_bp(13) < RARE_THRESHOLD_BP);
        assert!(global_rarity_bp(14) < RARE_THRESHOLD_BP);
    }
}
