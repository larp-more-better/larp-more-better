use crate::i18n::tr;
use crate::settings::{SettingId, Settings, value};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Conflict {
    RayReconstruction,
    Fixed60TripleFg,
}

impl Conflict {
    pub const ALL: [Conflict; 2] = [Conflict::RayReconstruction, Conflict::Fixed60TripleFg];

    pub fn title(self) -> &'static str {
        tr(match self {
            Conflict::RayReconstruction => "Ray Reconstruction mismatch",
            Conflict::Fixed60TripleFg => "Skodar 3× or more on a fixed 60 Hz",
        })
    }

    pub fn why(self) -> &'static str {
        tr(match self {
            Conflict::RayReconstruction => "It only works with DLSS as the upscaler.",
            Conflict::Fixed60TripleFg => {
                "3× or more under a 60 FPS cap leaves 20 or fewer real frames a second, which feels sluggish."
            }
        })
    }

    pub fn involves(self) -> &'static [SettingId] {
        match self {
            Conflict::RayReconstruction => &[SettingId::RayReconstruction, SettingId::Upscaler],
            Conflict::Fixed60TripleFg => &[SettingId::Refresh, SettingId::FrameGen],
        }
    }

    pub fn fix(self) -> (SettingId, u8) {
        match self {
            Conflict::RayReconstruction => (SettingId::RayReconstruction, value::OFF),
            Conflict::Fixed60TripleFg => (SettingId::FrameGen, value::FG_2X),
        }
    }

    pub fn active(self, s: &Settings) -> bool {
        match self {
            Conflict::RayReconstruction => {
                s.known(SettingId::RayReconstruction) == Some(value::ON)
                    && s.known(SettingId::Upscaler)
                        .is_some_and(|u| u != value::UPSCALER_DLSS)
            }
            Conflict::Fixed60TripleFg => {
                s.known(SettingId::Refresh) == Some(value::FPS_60)
                    && s.known(SettingId::FrameGen)
                        .is_some_and(|fg| fg >= value::FG_3X)
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct ConflictSet(u8);

impl ConflictSet {
    pub fn detect(s: &Settings) -> Self {
        let mut bits = 0u8;
        for (i, c) in Conflict::ALL.iter().enumerate() {
            if c.active(s) {
                bits |= 1 << i;
            }
        }
        Self(bits)
    }

    pub fn is_empty(self) -> bool {
        self.0 == 0
    }

    pub fn count(self) -> u32 {
        self.0.count_ones()
    }

    pub fn iter(self) -> impl Iterator<Item = Conflict> {
        Conflict::ALL
            .into_iter()
            .enumerate()
            .filter(move |(i, _)| self.0 & (1 << i) != 0)
            .map(|(_, c)| c)
    }

    pub fn first(self) -> Option<Conflict> {
        self.iter().next()
    }

    pub fn involves(self, id: SettingId) -> bool {
        self.iter().any(|c| c.involves().contains(&id))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clean() -> Settings {
        Settings::defaults()
    }

    #[test]
    fn defaults_are_conflict_free() {
        assert!(ConflictSet::detect(&clean()).is_empty());
    }

    #[test]
    fn each_conflict_is_detected_and_its_fix_clears_only_it() {
        let cases = [
            (
                Conflict::RayReconstruction,
                clean()
                    .with(SettingId::RayReconstruction, value::ON)
                    .with(SettingId::Upscaler, 1),
            ),
            (
                Conflict::Fixed60TripleFg,
                clean()
                    .with(SettingId::Refresh, value::FPS_60)
                    .with(SettingId::FrameGen, value::FG_3X),
            ),
        ];
        for (c, s) in cases {
            let set = ConflictSet::detect(&s);
            assert_eq!(set.iter().collect::<Vec<_>>(), vec![c]);
            for id in c.involves() {
                assert!(set.involves(*id));
            }
            let (id, v) = c.fix();
            let fixed = s.with(id, v);
            assert!(ConflictSet::detect(&fixed).is_empty(), "{c:?}");
        }
    }

    #[test]
    fn every_multiplier_from_3x_up_conflicts_with_a_60_fps_cap_and_2x_does_not() {
        let at_60 = clean().with(SettingId::Refresh, value::FPS_60);
        for fg in [value::FG_OFF, value::FG_2X] {
            assert!(
                ConflictSet::detect(&at_60.with(SettingId::FrameGen, fg)).is_empty(),
                "{fg}"
            );
        }
        for fg in value::FG_3X..=value::FG_6X {
            let s = at_60.with(SettingId::FrameGen, fg);
            assert_eq!(
                ConflictSet::detect(&s).iter().collect::<Vec<_>>(),
                vec![Conflict::Fixed60TripleFg],
                "{fg}"
            );
            let (id, v) = Conflict::Fixed60TripleFg.fix();
            assert!(ConflictSet::detect(&s.with(id, v)).is_empty(), "{fg}");
        }
    }

    #[test]
    fn ray_reconstruction_is_fine_with_dlss_whatever_the_denoiser_tuning() {
        let s = clean().with(SettingId::RayReconstruction, value::ON);
        assert!(ConflictSet::detect(&s).is_empty());
        for rt in [
            value::RT_STOCK,
            value::RT_CRISP,
            value::RT_MAX,
            value::RT_AUTO,
        ] {
            assert!(ConflictSet::detect(&s.with(SettingId::RtQuality, rt)).is_empty());
        }
        let s = s.with(SettingId::Upscaler, 1);
        assert_eq!(
            ConflictSet::detect(&s).first(),
            Some(Conflict::RayReconstruction)
        );
    }

    #[test]
    fn every_conflict_at_once_is_reported() {
        let s = clean()
            .with(SettingId::StreamlineFg, value::ON)
            .with(SettingId::RayReconstruction, value::ON)
            .with(SettingId::Upscaler, 1)
            .with(SettingId::Refresh, value::FPS_60)
            .with(SettingId::FrameGen, value::FG_3X);
        assert_eq!(ConflictSet::detect(&s).count(), Conflict::ALL.len() as u32);
    }

    #[test]
    fn streamline_routes_dlss_frame_generation_and_never_conflicts_with_it() {
        for fg in value::FG_OFF..=value::FG_6X {
            let s = clean()
                .with(SettingId::StreamlineFg, value::ON)
                .with(SettingId::FrameGen, fg);
            assert!(ConflictSet::detect(&s).is_empty(), "{fg}");
        }
        for c in Conflict::ALL {
            assert_ne!(c.fix().0, SettingId::StreamlineFg, "{c:?}");
            assert!(!c.involves().contains(&SettingId::StreamlineFg), "{c:?}");
        }
    }

    #[test]
    fn a_choice_the_menu_cannot_show_never_counts_as_a_conflict() {
        let s = clean()
            .with(SettingId::RayReconstruction, value::ON)
            .with_unknown(SettingId::Upscaler)
            .with(SettingId::FrameGen, value::FG_3X)
            .with_unknown(SettingId::Refresh);
        assert!(ConflictSet::detect(&s).is_empty());
    }
}
