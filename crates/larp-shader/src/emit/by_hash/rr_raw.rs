use super::Feed;

pub(in crate::emit) const OPAQUE: u64 = 0xfd83_93c7_f4e0_e3da;
pub(in crate::emit) const WATER: u64 = 0x0494_59e0_c78e_0d50;
pub(in crate::emit) const WATER_SSR: u64 = 0x1127_6d0c_8bbe_180a;
pub(in crate::emit) const CULL: u64 = 0x03e3_e267_83a5_799b;
pub(in crate::emit) const MATERIAL: u64 = 0xf0c9_1b4d_2578_f5bf;
pub const RR_RAW: [u64; 5] = [OPAQUE, WATER, WATER_SSR, CULL, MATERIAL];
pub(super) const RR_RAW_TAG: u64 = 0x5252_5f52_4157_0001;
pub(in crate::emit) const PROBES: u64 = 0x2dc3_64df_5d32_78b8;
pub(in crate::emit) const THIN_PROBES: u64 = 0x940c_2635_dc13_12f4;
pub(in crate::emit) const LIGHT_IN_TIME: u64 = 0x34fb_51b8_a031_2e82;
pub(in crate::emit) const CONES: u64 = 0x1171_43a2_78e9_a631;

pub(in crate::emit) static REPEATED_DRAWS: [(u64, usize); 19] = [
    (CONES, 0x230),
    (0x1990_de5f_0da4_0d2e, 0x1078),
    (0x20b2_9129_b7ef_19a1, 0x1070),
    (0x280c_a1bc_1c66_1b09, 0x3b4),
    (PROBES, 0x3b0),
    (0x4ffb_e3ba_14ce_55f2, 0x3a4),
    (0x50d8_d611_c254_e5ed, 0x3c0),
    (0x6a6b_a6d6_4dfa_b671, 0x3c0),
    (0x6edb_bef1_8c70_bf09, 0x448),
    (0x6f21_79fb_967a_d15a, 0x3bc),
    (0x6f62_5801_5564_a908, 0xd30),
    (0x743d_2704_6a43_14fb, 0xd44),
    (THIN_PROBES, 0x1090),
    (0xc940_b98b_5601_d7a8, 0x1078),
    (0xd0e2_a82c_01b3_fdf1, 0x3a8),
    (0xd19c_3feb_e49c_9d35, 0x3c4),
    (0xdcfe_cfae_48dc_eed5, 0xd30),
    (0xfbfc_d5cf_080a_1ed0, 0xd00),
    (0xfd6b_ee80_8eca_9976, 0x210),
];

pub(in crate::emit) fn repeated_draw(hash: u64) -> Option<usize> {
    REPEATED_DRAWS.iter().find(|draw| draw.0 == hash).map(|draw| draw.1)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct RrRaw {
    pub keep: u16,
}

impl RrRaw {
    pub const SETTLED: Self = Self { keep: 0x1000 };
    pub const SETTLED_STRONG: Self = Self { keep: 0x3000 };
    pub const DRAW_SHIFT: u32 = 0x112;
    pub const DRAW_LEAVES: u32 = 8;

    pub fn draw_shift(cycle: u32) -> u32 {
        let [x, y] = [0xc13f_a9a9_u32, 0x91e1_0da5].map(|step| cycle.wrapping_mul(step) >> 25);
        y << 7 | x
    }

    pub fn settles(hash: u64) -> bool {
        averaged(hash).is_some() && Self::light()
    }

    pub(in crate::emit) fn settled(self) -> bool {
        self.keep & Self::SETTLED.keep != 0
    }

    pub(in crate::emit) fn settled_strong(self) -> bool {
        self.keep & Self::SETTLED_STRONG.keep == Self::SETTLED_STRONG.keep
    }

    pub fn light() -> bool {
        #[cfg(test)]
        if let Some(asked) = LIGHT_ASKED.get() {
            return asked;
        }
        static ASKED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ASKED.get_or_init(|| {
            let read = |name| std::env::var(name).ok();
            light_asked(
                read("LARP_RR_RAW").as_deref(),
                read("LARP_RR_RAW_LIGHT").as_deref(),
            )
        })
    }

    pub fn kept_on(asked: Option<&str>) -> bool {
        let off = |asked: &str| ["0", "off", "false", "no"].iter().any(|no| asked.eq_ignore_ascii_case(no));
        !asked.map(str::trim).is_some_and(off)
    }
}

fn light_asked(raw: Option<&str>, light: Option<&str>) -> bool {
    let raw = raw.map(str::trim);
    let raw = raw == Some("1") || raw.is_some_and(|raw| raw.eq_ignore_ascii_case("arm"));
    raw && RrRaw::kept_on(light)
}

#[cfg(test)]
thread_local! {
    pub(in crate::emit) static LIGHT_ASKED: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

#[derive(Clone, Copy)]
pub(in crate::emit) struct Reserve {
    pub compare: usize,
    pub flags: (usize, u8),
}

pub(in crate::emit) fn reserve(hash: u64) -> Option<Reserve> {
    Some(match hash {
        PROBES => Reserve {
            compare: 0x1ff4,
            flags: (0x1f98, 16),
        },
        THIN_PROBES => Reserve {
            compare: 0x2cd4,
            flags: (0x2c74, 12),
        },
        _ => return None,
    })
}

#[derive(Clone, Copy)]
pub(in crate::emit) struct Cones {
    pub draws: [(usize, u8); 2],
    pub sums: [(usize, u8); 4],
    pub after: [usize; 2],
    pub done: usize,
}

impl Cones {
    pub const TURNS: [[f32; 2]; 3] = [[64.0, 128.0], [128.0, 64.0], [192.0, 192.0]];
}

pub(in crate::emit) fn cones(hash: u64) -> Option<Cones> {
    (hash == CONES).then_some(Cones {
        draws: [(0x41c, 12), (0x3b4, 13)],
        sums: [(0x11bc, 15), (0x11d8, 17), (0x11e8, 12), (0x1208, 13)],
        after: [0x11f4, 0x1204],
        done: 0x1210,
    })
}

#[derive(Clone, Copy)]
pub(in crate::emit) struct Gloss {
    pub first: usize,
    pub probe: u8,
    pub light: [u8; 3],
    pub store: usize,
}

#[derive(Clone, Copy)]
pub(in crate::emit) struct Gather {
    pub probes: [(usize, u8); 4],
    pub weights: [(usize, u8); 4],
    pub gloss: [Gloss; 2],
}

pub(in crate::emit) fn gather(hash: u64) -> Option<Gather> {
    Some(match hash {
        PROBES => Gather {
            probes: [(0x1754, 21), (0x1908, 20), (0x1754, 19), (0x1760, 18)],
            weights: [(0x173c, 27), (0x18e8, 25), (0x18e8, 24), (0x18f4, 23)],
            gloss: [
                Gloss {
                    first: 0x2068,
                    probe: 28,
                    light: [11, 12, 13],
                    store: 0x24b0,
                },
                Gloss {
                    first: 0x24cc,
                    probe: 28,
                    light: [3, 4, 5],
                    store: 0x27f0,
                },
            ],
        },
        THIN_PROBES => Gather {
            probes: [(0x21c4, 30), (0x2370, 27), (0x21c4, 24), (0x21d0, 23)],
            weights: [(0x21ac, 51), (0x2350, 31), (0x2350, 28), (0x235c, 25)],
            gloss: [
                Gloss {
                    first: 0x2e70,
                    probe: 33,
                    light: [12, 13, 14],
                    store: 0x31b8,
                },
                Gloss {
                    first: 0x31d4,
                    probe: 33,
                    light: [3, 4, 5],
                    store: 0x34f8,
                },
            ],
        },
        _ => return None,
    })
}

#[derive(Clone, Copy)]
pub(in crate::emit) struct Averaged {
    pub flags: (usize, u8),
    pub compare: usize,
    pub sign: usize,
    pub weight: (usize, u8),
    pub translucent: (usize, u8),
    pub darkness: [(usize, u8); 2],
}

pub(in crate::emit) fn averaged(hash: u64) -> Option<Averaged> {
    (hash == LIGHT_IN_TIME).then_some(Averaged {
        flags: (0x11f8, 20),
        compare: 0x1200,
        sign: 0x13b0,
        weight: (0x15bc, 34),
        translucent: (0x1a0c, 34),
        darkness: [(0x102c, 35), (0x1098, 24)],
    })
}

impl Default for RrRaw {
    fn default() -> Self {
        Self { keep: 0x444 }
    }
}

pub fn rr_raw(hash: u64) -> bool {
    RR_RAW.contains(&hash)
}

thread_local! {
    static RR_RAW_SCOPE: std::cell::Cell<Option<RrRaw>> = const { std::cell::Cell::new(None) };
}

pub(in crate::emit) fn with_rr_raw<R>(raw: RrRaw, f: impl FnOnce() -> R) -> R {
    crate::with_translation_setting(&RR_RAW_SCOPE, Some(raw), f)
}

pub(in crate::emit) fn scoped_rr_raw(hash: u64) -> Option<RrRaw> {
    if reserve(hash).is_some() || repeated_draw(hash).is_some() {
        return RrRaw::light().then_some(RrRaw { keep: 0 });
    }
    if averaged(hash).is_some() {
        let settled = RR_RAW_SCOPE.get().map_or(0, |raw| raw.keep & RrRaw::SETTLED_STRONG.keep);
        return RrRaw::light().then_some(RrRaw { keep: settled });
    }
    RR_RAW_SCOPE
        .get()
        .filter(|_| rr_raw(hash))
        .map(|raw| RrRaw {
            keep: if hash == CULL { raw.keep & 0xfff } else { 0 },
        })
}

pub(super) fn feed_rr_raw(hash: u64, f: &mut Feed) -> bool {
    let Some(raw) = scoped_rr_raw(hash) else {
        return false;
    };
    f.u64(RR_RAW_TAG);
    if hash == CULL || raw.settled() {
        f.u32(u32::from(raw.keep));
    }
    true
}

pub(in crate::emit) const DITHER: [usize; 8] = [
    0x334c, 0x3408, 0x34b8, 0x3730, 0x37dc, 0x3a68, 0x3b14, 0x3bc4,
];

#[derive(Clone, Copy)]
pub(in crate::emit) struct Prepass {
    pub frame: (usize, u8),
    pub constants: usize,
    pub table: usize,
    pub cvt: [usize; 2],
}

pub(in crate::emit) fn prepass(hash: u64) -> Option<Prepass> {
    Some(match hash {
        OPAQUE => Prepass {
            frame: (0x19dc, 56),
            constants: 0x1960,
            table: 0x1aac,
            cvt: [0x1abc, 0x1ab8],
        },
        WATER => Prepass {
            frame: (0x654, 4),
            constants: 0x5c8,
            table: 0x6dc,
            cvt: [0x6e8, 0x6ec],
        },
        WATER_SSR => Prepass {
            frame: (0x7b0, 26),
            constants: 0x74c,
            table: 0x80c,
            cvt: [0x818, 0x81c],
        },
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_reserve_light_follows_the_raw_switch() {
        for raw in [Some("1"), Some(" arm "), Some("ARM")] {
            for light in [None, Some("mix"), Some("1")] {
                assert!(light_asked(raw, light), "{raw:?} {light:?}");
            }
            for light in [Some("0"), Some(" off "), Some("OFF"), Some("false"), Some("No")] {
                assert!(!light_asked(raw, light), "{raw:?} {light:?}");
            }
        }
        for raw in [None, Some("0"), Some("off")] {
            assert!(!light_asked(raw, None), "{raw:?}");
        }
    }

    #[test]
    fn the_repeated_cones_split_the_turn_and_the_step_evenly_for_any_draw() {
        for own in 0..=255u32 {
            for draw in 0..2 {
                let mut parts: Vec<u32> = Cones::TURNS
                    .iter()
                    .map(|turn| (own + turn[draw] as u32) % 256)
                    .chain([own])
                    .collect();
                parts.sort_unstable();
                for pair in parts.windows(2) {
                    assert_eq!(pair[1] - pair[0], 64, "{own} {draw} {parts:?}");
                }
            }
        }
        for (pass, turn) in Cones::TURNS.iter().enumerate() {
            assert_eq!(turn[0], 64.0 * (pass + 1) as f32);
        }
    }

    #[test]
    fn the_draw_starts_where_the_title_does_and_lands_far_from_its_latest_places() {
        assert_eq!(RrRaw::draw_shift(0), 0);
        let place = |cycle| {
            let shift = RrRaw::draw_shift(cycle);
            assert!(shift < 1 << 14, "{cycle}");
            [shift & 0x7f, shift >> 7]
        };
        let apart = |a: u32, b: u32| {
            let along = a.abs_diff(b);
            along.min(128 - along)
        };
        for cycle in (0..4096).chain(u32::MAX / 8 - 64..=u32::MAX / 8) {
            let [x, y] = place(cycle);
            for before in cycle.saturating_sub(8)..cycle {
                let [u, v] = place(before);
                let far = apart(x, u).max(apart(y, v));
                assert!(far >= 16, "{before} and {cycle} are {far} texels apart");
            }
        }
    }

    #[test]
    fn every_program_with_a_repeated_draw_joins_the_raw_edits_with_the_light() {
        assert!(REPEATED_DRAWS.windows(2).all(|pair| pair[0].0 < pair[1].0));
        for (hash, at) in REPEATED_DRAWS {
            assert_eq!(repeated_draw(hash), Some(at), "{hash:016x}");
            assert!(!rr_raw(hash) && !RrRaw::settles(hash), "{hash:016x}");
            for asked in [false, true] {
                crate::with_translation_setting(&LIGHT_ASKED, Some(asked), || {
                    assert_eq!(scoped_rr_raw(hash), asked.then_some(RrRaw { keep: 0 }), "{hash:016x}");
                    let mut feed = Feed(blake3::Hasher::new());
                    assert_eq!(feed_rr_raw(hash, &mut feed), asked, "{hash:016x}");
                });
            }
        }
        for hash in RR_RAW.into_iter().chain([LIGHT_IN_TIME]) {
            assert_eq!(repeated_draw(hash), None, "{hash:016x}");
        }
    }

    #[test]
    fn only_the_light_average_has_a_settled_form_and_only_with_the_light() {
        let digest = |hash| {
            let mut feed = Feed(blake3::Hasher::new());
            feed_rr_raw(hash, &mut feed).then(|| *feed.0.finalize().as_bytes())
        };
        let every = RR_RAW.into_iter().chain([PROBES, THIN_PROBES, LIGHT_IN_TIME]);
        for asked in [false, true] {
            crate::with_translation_setting(&LIGHT_ASKED, Some(asked), || {
                for hash in every.clone() {
                    let averages = hash == LIGHT_IN_TIME;
                    assert_eq!(RrRaw::settles(hash), averages && asked, "{hash:016x} {asked}");
                    let base = digest(hash);
                    let default = with_rr_raw(RrRaw::default(), || digest(hash));
                    let [settled, strong] =
                        [RrRaw::SETTLED, RrRaw::SETTLED_STRONG].map(|raw| with_rr_raw(raw, || digest(hash)));
                    if averages {
                        assert_eq!(default, base, "{asked}");
                        assert_eq!([settled != base, strong != base, strong != settled], [asked; 3]);
                    }
                }
                for level in [RrRaw::SETTLED, RrRaw::SETTLED_STRONG] {
                    with_rr_raw(level, || {
                        assert_eq!(scoped_rr_raw(LIGHT_IN_TIME), asked.then_some(level));
                        for hash in [PROBES, THIN_PROBES] {
                            assert_eq!(scoped_rr_raw(hash), asked.then_some(RrRaw { keep: 0 }), "{hash:016x}");
                        }
                    });
                }
                assert_eq!(scoped_rr_raw(LIGHT_IN_TIME), asked.then_some(RrRaw { keep: 0 }));
            });
        }
    }

    #[test]
    fn only_the_reserve_light_programs_join_the_raw_edits_with_the_light() {
        for hash in [PROBES, THIN_PROBES, LIGHT_IN_TIME] {
            assert!(!rr_raw(hash));
            for asked in [false, true] {
                crate::with_translation_setting(&LIGHT_ASKED, Some(asked), || {
                    assert_eq!(scoped_rr_raw(hash).is_some(), asked);
                    let mut feed = Feed(blake3::Hasher::new());
                    assert_eq!(feed_rr_raw(hash, &mut feed), asked);
                    assert_eq!(scoped_rr_raw(OPAQUE), None);
                });
            }
        }
    }
}
