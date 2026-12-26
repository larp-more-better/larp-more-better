use crate::line::Line;

/// Maximum number of achievement rows carried in a zero-allocation UI snapshot.
pub const MAX_ACHIEVEMENTS: usize = 64;
/// Default hold time (seconds) for an achievement toast before sliding/fading out.
pub const ACHIEVEMENT_TOAST_HOLD_S: f64 = 4.5;
/// Slide/fade transition window (seconds) used when stepping between queued notices.
pub const ACHIEVEMENT_TOAST_FADE_S: f64 = 0.35;
/// Capacity of the in-shell FIFO achievement toast ring buffer.
pub const ACHIEVEMENT_TOAST_QUEUE_CAP: usize = 16;
/// Global unlock share threshold below which an achievement counts as Rare (`< 10.0%`).
pub const RARE_THRESHOLD_BP: u16 = 1_000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum AchievementTier {
    #[default]
    Bronze,
    Silver,
    Gold,
    Mythic,
}

impl AchievementTier {
    pub const fn is_rare(self) -> bool {
        matches!(self, Self::Gold | Self::Mythic)
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Bronze => "Bronze",
            Self::Silver => "Silver",
            Self::Gold => "Gold",
            Self::Mythic => "Mythic",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum AchievementToastsMode {
    #[default]
    Auto,
    On,
    Off,
}

impl AchievementToastsMode {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::On => "On",
            Self::Off => "Off",
        }
    }

    pub const fn as_toml_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::On => "on",
            Self::Off => "off",
        }
    }

    pub const fn step(self, delta: i32) -> Self {
        const ALL: [AchievementToastsMode; 3] = [
            AchievementToastsMode::Auto,
            AchievementToastsMode::On,
            AchievementToastsMode::Off,
        ];
        let idx = match self {
            Self::Auto => 0,
            Self::On => 1,
            Self::Off => 2,
        };
        ALL[(idx + delta).rem_euclid(3) as usize]
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum AchievementToastPosition {
    #[default]
    TopCenter,
    BottomCenter,
    TopRight,
    BottomRight,
}

impl AchievementToastPosition {
    pub const fn label(self) -> &'static str {
        match self {
            Self::TopCenter => "Top Center",
            Self::BottomCenter => "Bottom Center",
            Self::TopRight => "Top Right",
            Self::BottomRight => "Bottom Right",
        }
    }

    pub const fn short_label(self) -> &'static str {
        match self {
            Self::TopCenter => "Top Ctr",
            Self::BottomCenter => "Btm Ctr",
            Self::TopRight => "Top Right",
            Self::BottomRight => "Btm Right",
        }
    }

    pub const fn as_toml_str(self) -> &'static str {
        match self {
            Self::TopCenter => "top_center",
            Self::BottomCenter => "bottom_center",
            Self::TopRight => "top_right",
            Self::BottomRight => "bottom_right",
        }
    }

    pub const fn step(self, delta: i32) -> Self {
        const ALL: [AchievementToastPosition; 4] = [
            AchievementToastPosition::TopCenter,
            AchievementToastPosition::BottomCenter,
            AchievementToastPosition::TopRight,
            AchievementToastPosition::BottomRight,
        ];
        let idx = match self {
            Self::TopCenter => 0,
            Self::BottomCenter => 1,
            Self::TopRight => 2,
            Self::BottomRight => 3,
        };
        ALL[(idx + delta).rem_euclid(4) as usize]
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum AchievementFilter {
    #[default]
    All,
    Unlocked,
    Locked,
    Rare,
}

impl AchievementFilter {
    pub const ALL: [Self; 4] = [Self::All, Self::Unlocked, Self::Locked, Self::Rare];

    pub const fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Unlocked => "Unlocked",
            Self::Locked => "Locked",
            Self::Rare => "Rare",
        }
    }

    pub const fn step(self, delta: i32) -> Self {
        let idx = match self {
            Self::All => 0,
            Self::Unlocked => 1,
            Self::Locked => 2,
            Self::Rare => 3,
        };
        Self::ALL[(idx + delta).rem_euclid(4) as usize]
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum AchievementSort {
    /// The catalog's default ID order (with Mythic/Completionist last).
    #[default]
    Default,
    /// Lowest global player unlock share first.
    Rarest,
    /// Highest global player unlock share first.
    Common,
}

impl AchievementSort {
    pub const ALL: [Self; 3] = [Self::Default, Self::Rarest, Self::Common];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Default => "Default",
            Self::Rarest => "Rarest",
            Self::Common => "Common",
        }
    }

    pub const fn step(self, delta: i32) -> Self {
        let idx = match self {
            Self::Default => 0,
            Self::Rarest => 1,
            Self::Common => 2,
        };
        Self::ALL[(idx + delta).rem_euclid(3) as usize]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct AchievementNotice {
    pub id: u32,
    pub title: Line<64>,
    pub subtitle: Line<64>,
    pub gamerscore: u16,
    pub tier: AchievementTier,
    pub secret: bool,
    pub progress_only: bool,
    pub position: AchievementToastPosition,
}

impl Default for AchievementNotice {
    fn default() -> Self {
        Self {
            id: 0,
            title: Line::new(),
            subtitle: Line::new(),
            gamerscore: 0,
            tier: AchievementTier::Bronze,
            secret: false,
            progress_only: false,
            position: AchievementToastPosition::TopCenter,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AchievementSettingsView {
    pub enabled: bool,
    pub toasts: AchievementToastsMode,
    pub sound: bool,
    pub volume: u8,
    pub position: AchievementToastPosition,
    pub hide_secrets: bool,
    pub progress_toasts: bool,
}

impl Default for AchievementSettingsView {
    fn default() -> Self {
        Self {
            enabled: false,
            toasts: AchievementToastsMode::Auto,
            sound: true,
            volume: 50,
            position: AchievementToastPosition::TopCenter,
            hide_secrets: true,
            progress_toasts: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AchievementRowView {
    pub id: u32,
    pub title: Line<48>,
    pub description: Line<96>,
    pub gamerscore: u16,
    pub tier: AchievementTier,
    pub percent: u8,
    pub max_value: u32,
    pub hidden: bool,
    pub imported: bool,
    /// Global player unlock share in basis points (`0.01%` units, e.g. `3543` = `35.4%`; `0` = unavailable).
    pub global_rarity_bp: u16,
    pub unlocked_date: Line<24>,
}

impl Default for AchievementRowView {
    fn default() -> Self {
        Self {
            id: 0,
            title: Line::new(),
            description: Line::new(),
            gamerscore: 0,
            tier: AchievementTier::Bronze,
            percent: 0,
            max_value: 1,
            hidden: false,
            imported: false,
            global_rarity_bp: 0,
            unlocked_date: Line::new(),
        }
    }
}

impl AchievementRowView {
    pub const fn unlocked(&self) -> bool {
        self.percent >= 100
    }

    pub const fn masked(&self, hide_secrets: bool) -> bool {
        hide_secrets && self.hidden && !self.unlocked()
    }

    pub const fn has_global_rarity(&self) -> bool {
        self.global_rarity_bp > 0
    }

    pub const fn is_globally_rare(&self) -> bool {
        self.global_rarity_bp > 0 && self.global_rarity_bp < RARE_THRESHOLD_BP
    }

    /// Formats the global player unlock percentage with one decimal place (e.g. `35.4%`),
    /// or empty when no public rarity figure is available.
    pub fn global_rarity_label(&self) -> Line<12> {
        if self.global_rarity_bp == 0 {
            return Line::new();
        }
        let tenths = (u32::from(self.global_rarity_bp) + 5) / 10;
        Line::format(format_args!("{}.{}%", tenths / 10, tenths % 10))
    }

    pub fn current_value(&self) -> u32 {
        if self.max_value <= 1 {
            u32::from(self.unlocked())
        } else if self.percent >= 100 {
            self.max_value
        } else {
            ((u64::from(self.max_value) * u64::from(self.percent)) / 100) as u32
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AchievementsSnapshot {
    pub settings: AchievementSettingsView,
    pub unlocked_base: u16,
    pub total_base: u16,
    pub earned_gamerscore: u32,
    pub total_gamerscore: u32,
    pub external_mod: Line<48>,
    pub rows: [AchievementRowView; MAX_ACHIEVEMENTS],
    pub len: usize,
}

impl Default for AchievementsSnapshot {
    fn default() -> Self {
        Self {
            settings: AchievementSettingsView::default(),
            unlocked_base: 0,
            total_base: 0,
            earned_gamerscore: 0,
            total_gamerscore: 0,
            external_mod: Line::new(),
            rows: [AchievementRowView::default(); MAX_ACHIEVEMENTS],
            len: 0,
        }
    }
}

impl AchievementsSnapshot {
    pub fn rows(&self) -> &[AchievementRowView] {
        &self.rows[..self.len.min(MAX_ACHIEVEMENTS)]
    }

    pub fn matches_filter(row: &AchievementRowView, filter: AchievementFilter) -> bool {
        match filter {
            AchievementFilter::All => true,
            AchievementFilter::Unlocked => row.unlocked(),
            AchievementFilter::Locked => !row.unlocked(),
            AchievementFilter::Rare => row.is_globally_rare(),
        }
    }

    pub fn filtered_count(&self, filter: AchievementFilter) -> usize {
        self.rows()
            .iter()
            .filter(|r| Self::matches_filter(r, filter))
            .count()
    }

    pub fn filtered_nth(&self, filter: AchievementFilter, index: usize) -> Option<&AchievementRowView> {
        self.rows()
            .iter()
            .filter(|r| Self::matches_filter(r, filter))
            .nth(index)
    }

    /// Returns indices into `self.rows()` matching `filter`, ordered by `sort`,
    /// without heap allocation. Rows lacking a global rarity figure stay at the
    /// end under `Rarest` and `Common`.
    pub fn sorted_filtered_indices(
        &self,
        filter: AchievementFilter,
        sort: AchievementSort,
    ) -> ([usize; MAX_ACHIEVEMENTS], usize) {
        let rows = self.rows();
        let mut out = [0usize; MAX_ACHIEVEMENTS];
        let mut n = 0usize;
        for (i, row) in rows.iter().enumerate() {
            if Self::matches_filter(row, filter) && n < MAX_ACHIEVEMENTS {
                out[n] = i;
                n += 1;
            }
        }
        let slice = &mut out[..n];
        match sort {
            AchievementSort::Default => {}
            AchievementSort::Rarest => {
                slice.sort_by_key(|&i| {
                    let r = &rows[i];
                    let missing = u8::from(!r.has_global_rarity());
                    (missing, r.global_rarity_bp, i)
                });
            }
            AchievementSort::Common => {
                slice.sort_by_key(|&i| {
                    let r = &rows[i];
                    let missing = u8::from(!r.has_global_rarity());
                    (missing, std::cmp::Reverse(r.global_rarity_bp), i)
                });
            }
        }
        (out, n)
    }

    pub fn unlocked_count(&self) -> usize {
        self.rows().iter().filter(|r| r.unlocked()).count()
    }

    pub fn locked_count(&self) -> usize {
        self.rows().iter().filter(|r| !r.unlocked()).count()
    }

    pub fn rare_count(&self) -> usize {
        self.rows().iter().filter(|r| r.is_globally_rare()).count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row_with_rarity(id: u32, rarity_bp: u16, unlocked: bool) -> AchievementRowView {
        AchievementRowView {
            id,
            percent: if unlocked { 100 } else { 0 },
            global_rarity_bp: rarity_bp,
            ..Default::default()
        }
    }

    #[test]
    fn global_rarity_formats_with_one_decimal() {
        assert_eq!(row_with_rarity(1, 9952, false).global_rarity_label().as_str(), "99.5%");
        assert_eq!(row_with_rarity(13, 63, false).global_rarity_label().as_str(), "0.6%");
        assert_eq!(row_with_rarity(14, 107, false).global_rarity_label().as_str(), "1.1%");
        assert_eq!(row_with_rarity(15, 497, false).global_rarity_label().as_str(), "5.0%");
        assert_eq!(row_with_rarity(1000, 0, false).global_rarity_label().as_str(), "");
    }

    #[test]
    fn rare_filter_and_rarity_sort_order_rows_cleanly() {
        let mut snap = AchievementsSnapshot::default();
        snap.rows[0] = row_with_rarity(1, 9952, true);
        snap.rows[1] = row_with_rarity(13, 63, false);
        snap.rows[2] = row_with_rarity(15, 497, true);
        snap.rows[3] = row_with_rarity(1000, 0, false);
        snap.len = 4;

        assert_eq!(snap.rare_count(), 2);
        assert_eq!(snap.filtered_count(AchievementFilter::Rare), 2);

        let (rarest, n) = snap.sorted_filtered_indices(AchievementFilter::All, AchievementSort::Rarest);
        assert_eq!(n, 4);
        assert_eq!(&rarest[..n], &[1, 2, 0, 3]); // 0.6%, 5.0%, 99.5%, unranked

        let (common, n) = snap.sorted_filtered_indices(AchievementFilter::All, AchievementSort::Common);
        assert_eq!(n, 4);
        assert_eq!(&common[..n], &[0, 2, 1, 3]); // 99.5%, 5.0%, 0.6%, unranked

        let (rare_only, n) = snap.sorted_filtered_indices(AchievementFilter::Rare, AchievementSort::Rarest);
        assert_eq!(n, 2);
        assert_eq!(&rare_only[..n], &[1, 2]);
    }
}
