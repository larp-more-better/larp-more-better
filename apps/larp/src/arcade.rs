//! The mini-games played on a home console, on an ultrawide screen.
//!
//! Their scripts draw the HUD as sprites. They get a sprite's width right for
//! any screen, but count its place from the left edge of the screen as if
//! that were 16:9: on 32:9 the whole HUD is squeezed into the left half. It is
//! put where the title's own HUD is: in the 16:9 middle, or its left and right
//! parts at the screen's edges.
//!
//! Pictures stretched over the whole screen (the hand of blood at the end of
//! Street Trash III, the sheet behind the notes of Tenebrae Lux) take the 16:9
//! middle; beside those that hide the scene, a wider screen is black. The frame
//! Time Jackers has around its picture goes with the HUD: around the middle, or
//! around the whole screen with only its plain lines made longer.
//!
//! What points at something in the scene (the pins over things to pick up, the
//! arrow at the player, a sight) is where it belongs already, and so is
//! the rim of blood of a hit. None of those are listed. The sight of Bang! For
//! Your Buck and the hole of its shot are in [`crate::arcade_sight`].

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};

use crate::hud_center::{call_code, since};

/// The native that draws a sprite of a texture dictionary, at its call of the
/// function that does it.
const DRAW_SITE: usize = 0x03c0_7cec;
const DRAW: usize = 0x03c3_4910;
/// The render target scripts draw to now (0: the screen).
const TARGET: usize = 0x09e2_4988;

static BASE: AtomicUsize = AtomicUsize::new(0);
/// The share of the screen's width that 16:9 takes (f32 bits).
static SHARE: AtomicU32 = AtomicU32::new(0);
/// Whether the HUD is at the screen's edges.
static EDGES: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    /// Of a game's HUD alone.
    Hud(usize),
    /// Of its HUD, and maybe of its other pages: part of the HUD while that
    /// is up.
    Shared(usize),
    /// Of pages (cards to choose from, a menu's marks) that may be laid out
    /// either way: moved while all of them lie in the screen's left part.
    Page(usize),
    /// Of a game seen in a television, counted from the left: goes to the
    /// middle with it, wherever the HUD is.
    Inside,
    /// Numbers for two things there: the shells left, counted from the left,
    /// and the kill streak, placed right already on its right side.
    Count,
    /// Of a game's HUD, placed right already from the screen's right edge.
    Right,
    /// The frame around the game's picture.
    Around,
    /// Stretched over the whole screen, made for one of 16:9.
    Frame,
    /// The pause menu's logo, whose width does not follow the screen's: it
    /// gets the one that belongs to its height ([`LOGO`]).
    Wide,
    /// A picture behind or around all else, stretched over the whole screen
    /// too or at its own shape: what it leaves free beside it is black.
    Surround,
}

/// Street Trash III, Time Jackers, Bang! For Your Buck.
const STREET: usize = 0;
const JACKERS: usize = 1;
const BUCK: usize = 2;
const GAMES: usize = 3;

/// The logo's width for its height at 16:9, both in shares of the screen's.
const LOGO: f32 = 0.8;

use Kind::{Around, Count, Frame, Hud, Inside, Page, Right, Shared, Surround, Wide};

/// By the texture's name: the first half of its 128-bit MurmurHash3 (x64).
/// Those without a name here were told by eye.
#[rustfmt::skip]
const SPRITES: [(u64, Kind); 122] = [
    // survivor_hud_: background_bar, main_bar, end_bar
    (0xee85_6efb_55f0_7172, Hud(STREET)), (0x6a37_d3cb_069b_f2b9, Hud(STREET)), (0x7a17_7380_85cf_41bf, Hud(STREET)),
    // survivor_hud_texture_: avatar, bar, overlay_1 to overlay_3
    (0x5dbf_a5c6_3531_358a, Hud(STREET)), (0xc025_1580_3425_f927, Hud(STREET)),
    (0x7fa5_04b1_4364_92a7, Hud(STREET)), (0xc621_9f05_36cf_a7cd, Hud(STREET)), (0x9f64_d714_a36f_8aed, Hud(STREET)),
    // weapon_long, weapon_short, and the gears' frame
    (0x18da_505e_89e7_195e, Hud(STREET)), (0x31a6_b8cc_f35e_e4a5, Hud(STREET)), (0xa8cc_92f1_bbc2_9614, Hud(STREET)),
    // The bars' heart, bolt and chevrons (those of the pins have a ring).
    (0xd202_c09d_c1aa_a5b9, Hud(STREET)), (0x8372_b333_2c70_aee0, Hud(STREET)), (0x09ef_db1a_da9f_a940, Hud(STREET)),
    // ammo, cards_icon, cog, level_text, life_icon, numbers_small
    (0xe5ae_0e93_ff53_a578, Shared(STREET)), (0x0441_ec4b_847a_8ca0, Shared(STREET)), (0x0666_0623_57ff_6989, Shared(STREET)),
    (0xeea7_0b86_bc71_1d9d, Shared(STREET)), (0xb192_2b55_b011_343c, Shared(STREET)), (0xdfee_1f88_7f6c_6353, Shared(STREET)),
    // The clock's digits, no limit, a med kit's cross, KILL STREAK
    (0x8027_d2b4_0599_f580, Shared(STREET)), (0x009a_753c_48e6_c7ec, Shared(STREET)), (0xa760_baf2_daa9_6eaf, Shared(STREET)),
    (0xb9b2_4b9a_d84f_749b, Shared(STREET)),
    // The weapons
    (0x2c99_718a_be50_39d4, Shared(STREET)), (0x3f9c_b138_3658_51b3, Shared(STREET)), (0x58c6_5932_0b6a_a5db, Shared(STREET)),
    (0x63b3_e5d3_fb5f_f3e6, Shared(STREET)), (0x6eaa_2b20_f7ad_d5d6, Shared(STREET)), (0x70d9_d505_27b3_3cf0, Shared(STREET)),
    (0xaf64_7488_29df_0598, Shared(STREET)), (0xc841_24b2_7772_d42f, Shared(STREET)), (0xcea6_1d72_ded2_4fc3, Shared(STREET)),
    // card_pack, leaderboard_select, loading
    (0x759e_1b03_f2f2_ce22, Page(STREET)), (0x2106_1fb1_1828_d160, Page(STREET)), (0x21af_cc10_92f1_7f81, Page(STREET)),
    // topdownshooter_empty_frame, topdownshooter_end_screen
    (0x67cb_38ba_d1e3_b358, Around), (0x9d82_b2bd_3835_396f, Frame),
    // Its loading page
    (0xdeef_fe71_b7bf_9601, Surround),
    // topdownshooter_hud_texture_: bar, comms, comms_bg, avatar_jack, avatar_chronos
    (0x8e46_266a_c69f_15bd, Hud(JACKERS)), (0xe510_d255_e0ee_e909, Hud(JACKERS)), (0xadb1_6c3c_19a0_c263, Hud(JACKERS)),
    (0x4095_1a08_d58f_7603, Hud(JACKERS)), (0x1f79_9ad3_2e6e_c8f1, Hud(JACKERS)),
    // name_jack, name_unknown, COMMANDER CHRONOS, wave
    (0x7cef_202c_defd_a161, Hud(JACKERS)), (0x15ef_644e_c2db_9079, Hud(JACKERS)), (0x0a35_3891_4df6_57a7, Hud(JACKERS)),
    (0xe800_f856_0b08_8eb5, Hud(JACKERS)),
    // weapon_auto, _pistol, _shotgun, their slots' light and ammunition
    (0x9462_89fb_a52e_3948, Hud(JACKERS)), (0x2596_9fbe_87b9_7f1c, Hud(JACKERS)), (0x3f7d_c9ed_48d4_edc6, Hud(JACKERS)),
    (0x6ee4_b4e4_7bd4_7ab2, Hud(JACKERS)), (0x7377_7995_4f8a_a3e4, Hud(JACKERS)), (0xad4b_0ecd_dc08_e726, Hud(JACKERS)),
    (0x6b35_32fa_2160_ecb3, Hud(JACKERS)), (0x0fa0_4fb4_0724_79cf, Hud(JACKERS)), (0x53cd_2cec_e1a7_c9cf, Hud(JACKERS)),
    // auto_ammo, pistol_ammo, shotgun_ammo, small_ammo, a strip of rounds
    (0x503e_5d5e_ecde_13d9, Hud(JACKERS)), (0x7bde_cdae_af8a_bbf3, Hud(JACKERS)), (0x9bc3_6031_b456_cfa2, Hud(JACKERS)),
    (0x07f0_2239_e176_fa94, Hud(JACKERS)), (0x498c_0c0d_d688_1581, Hud(JACKERS)),
    // hits_box, multi_box, numbers, timer_empty, timer_fill, timer_icon
    (0x0ba7_66f1_7f0c_2673, Shared(JACKERS)), (0x8343_2151_b761_c3a6, Shared(JACKERS)), (0xc884_a2bf_67d9_0ea1, Shared(JACKERS)),
    (0x17fe_9856_39cc_ce4d, Shared(JACKERS)), (0x68d9_eeff_039a_d38d, Shared(JACKERS)), (0x04c7_a519_43ca_ae21, Shared(JACKERS)),
    // topdownshooter_hud_static_heavy and _light, bars
    (0xe087_9697_11ba_4528, Shared(JACKERS)), (0xfc04_fe99_97d9_46d2, Shared(JACKERS)), (0x194c_d092_5c08_ea0d, Shared(JACKERS)),
    (0x1ce2_2170_3f70_b527, Shared(JACKERS)),
    // box, frame_bottom, lines, logo, times_up
    (0x77f3_0b4d_4767_5436, Page(JACKERS)), (0x44f1_3eb7_47b9_2d81, Page(JACKERS)), (0x5a20_5d07_44bd_d47d, Page(JACKERS)),
    (0x1be6_e8cc_799b_164c, Page(JACKERS)), (0xd8d3_c8fe_6fe5_598c, Page(JACKERS)),
    // firstpersonshooter_hud_texture_: ammo, highlight, kill_numbers, kills,
    // line, lock, multi, numbers
    (0xe6bd_90a4_bf5c_d7a0, Inside), (0xa607_e52d_15de_2be9, Page(BUCK)), (0xb2a6_5482_52c0_1156, Count),
    (0x1a2e_e616_b9f7_0a87, Page(BUCK)), (0x4b9a_028d_2f81_1a89, Page(BUCK)), (0x7853_5244_682b_24b2, Page(BUCK)),
    (0x5783_f059_bfee_b866, Page(BUCK)), (0x4165_27fc_1563_741f, Page(BUCK)),
    // frame_1 to frame_3 and the same locked, does, SHOOT BUCKS
    (0x366b_ee5b_e30f_2a39, Page(BUCK)), (0x6db9_3b58_b852_54af, Page(BUCK)), (0x8460_2a9c_640a_072f, Page(BUCK)),
    (0x37fb_aaa9_f9c7_1f1a, Page(BUCK)), (0xdc8b_d3ee_a118_85ee, Page(BUCK)), (0xe32d_116c_ee9e_5997, Page(BUCK)),
    (0xc2e7_6982_cb11_5d73, Page(BUCK)), (0x241e_ab1b_7f76_611e, Page(BUCK)),
    // HIGH SCORE, TOTAL FUNDS, SHOOT TO START, letters
    (0x18cd_8c90_58f5_15d1, Page(BUCK)), (0xfc79_03f8_cc48_6d46, Page(BUCK)), (0xcd07_bb48_51ef_c72b, Page(BUCK)),
    (0xb660_118a_09b9_fbf2, Page(BUCK)),
    // The badges of its results: a buck, a doe, a squirrel, a paw, shells,
    // a target, a watch, a ribbon
    (0xbba7_4194_5b7f_3d3d, Inside), (0xfbd2_4ec7_afc3_4a8c, Inside), (0x4ed0_65fc_0c07_1560, Inside),
    (0x4d14_f4b0_f77c_8c62, Inside), (0x3d6a_e4a5_4321_3310, Inside), (0x76db_20cf_a073_dc8d, Inside),
    (0x6e9c_24f1_9d01_28d4, Inside), (0xfba8_3a68_185c_7782, Inside),
    // STAGE COMPLETE, RELOAD, its logo, GO!, GET READY, LOW CASH, BANKRUPT!,
    // KILLING FRENZY!
    (0x0e32_6723_1963_a51e, Frame), (0xaa3e_53ed_b7cf_95fc, Frame), (0xc6f9_0a48_4992_fc8b, Wide),
    (0x03f0_d32a_8014_4bb4, Frame), (0x831d_6824_5ea8_8787, Frame), (0x79d3_ca62_641a_20c0, Frame),
    (0xaff6_4dec_7e2c_6424, Frame), (0xcb8b_c2a4_ba8e_0676, Frame),
    // Its backgrounds, and the television it is seen in
    (0x180b_211e_fed3_e332, Surround), (0x83ae_bd19_050e_2379, Surround), (0x4aa7_d313_5228_36d8, Surround),
    (0x9dae_96de_7843_5515, Surround), (0x692a_321b_6f7d_5b76, Surround),
    // The hand of blood; the notes' sheet, empty and with a "?"
    (0xee1b_830c_6c25_7138, Surround), (0xa22e_bb05_1c01_f5b1, Surround), (0xc199_bb58_ddb7_0a2d, Surround),
    // The lighthouse of Tenebrae Lux that says the game is being saved
    (0x0ae3_0f00_0e3b_dd25, Right),
];

/// When the sprites of each game were last seen where, in seconds.
struct Seen {
    /// Its HUD.
    hud: [f32; GAMES],
    /// A page's sprite left of the 16:9 middle, and one right of the part
    /// that is laid out from the left.
    left: [f32; GAMES],
    right: [f32; GAMES],
}

impl Seen {
    const NOTHING: Self = Self {
        hud: [f32::MIN; GAMES],
        left: [f32::MIN; GAMES],
        right: [f32::MIN; GAMES],
    };

    /// Where a sprite belongs whose middle is at `x` and which is `width`
    /// wide, both in shares of the screen's width, of which 16:9 takes `share`.
    fn placed(
        &mut self,
        kind: Kind,
        x: f32,
        width: f32,
        share: f32,
        edges: bool,
        now: f32,
    ) -> (f32, f32) {
        /// How long what was seen counts, in seconds.
        const LATELY: f32 = 0.3;
        const NEAR: f32 = 0.01;
        let lately = |at: f32| now - at < LATELY;
        let (half, room) = (width.abs() / 2.0, (1.0 - share) / 2.0);
        // One in the very middle of the screen was put there.
        let central = (x - 0.5).abs() < 0.002;
        let fits = !central && x + half <= share + NEAR;
        let counted = match kind {
            Kind::Frame | Kind::Surround => {
                // One for the left part that 16:9 takes goes to the middle.
                if (x - share / 2.0).abs() < 0.002 && (width.abs() - share).abs() < NEAR {
                    return (0.5, width);
                }
                let whole = central && width.abs() > 1.0 - NEAR;
                return (x, if whole { width * share } else { width });
            }
            Kind::Around => {
                return (
                    x,
                    if central && !edges {
                        width * share
                    } else {
                        width
                    },
                );
            }
            Kind::Right => {
                return (
                    if !edges && x > 1.0 - room {
                        x - room
                    } else {
                        x
                    },
                    width,
                );
            }
            Kind::Wide => return (x, if central { width * share } else { width }),
            Kind::Count => return (if x < 0.6 * share { x + room } else { x }, width),
            Kind::Inside => return (if fits { x + room } else { x }, width),
            Kind::Hud(game) => {
                if fits {
                    self.hud[game] = now;
                }
                fits
            }
            Kind::Shared(game) => fits && lately(self.hud[game]),
            Kind::Page(game) => {
                if fits && x - half < room - NEAR {
                    self.left[game] = now;
                }
                if !central && !fits {
                    self.right[game] = now;
                }
                fits && lately(self.left[game]) && !lately(self.right[game])
            }
        };
        let aside = match x / share {
            _ if !counted => 0.0,
            _ if !edges || matches!(kind, Kind::Page(_)) => room,
            at if at < 0.4 => 0.0,
            at if at > 0.6 => 2.0 * room,
            _ => room,
        };
        (x + aside, width)
    }
}

/// The middle and width of what a [`Kind::Surround`] leaves free on its left
/// and right.
fn beside(x: f32, width: f32, share: f32) -> [Option<(f32, f32)>; 2] {
    let half = width.abs() / 2.0;
    if half * 2.0 < share - 0.01 {
        return [None; 2]; // a small one, not around the game's picture
    }
    [(0.0, x - half), (x + half, 1.0)]
        .map(|(from, to)| (to - from > 0.0005).then_some(((from + to) / 2.0, to - from)))
}

/// The parts of the frame for the whole screen: each one's middle and width on
/// it, and from where to where of the texture's width it shows. Between the
/// corners and the mark in the middle are plain lines.
fn around(share: f32) -> [(f32, f32, f32, f32); 5] {
    const CORNER: f32 = 0.1;
    const MARK: f32 = 0.35;
    let (corner, mark) = (CORNER * share, 0.5 - (0.5 - MARK) * share);
    let part = |from: f32, to: f32, u0: f32, u1: f32| ((from + to) / 2.0, to - from, u0, u1);
    [
        part(0.0, corner, 0.0, CORNER),
        part(corner, mark, CORNER, MARK),
        part(mark, 1.0 - mark, MARK, 1.0 - MARK),
        part(1.0 - mark, 1.0 - corner, 1.0 - MARK, 1.0 - CORNER),
        part(1.0 - corner, 1.0, 1.0 - CORNER, 1.0),
    ]
}

static SEEN: Mutex<Seen> = Mutex::new(Seen::NOTHING);

type Draw = unsafe extern "system" fn(
    u64,
    u64,
    f32,
    f32,
    f32,
    f32,
    f32,
    u32,
    u32,
    u32,
    u32,
    u32,
    f32,
    f32,
    f32,
    f32,
);

/// In place of the title's call: the names of the texture and its dictionary,
/// then where the sprite's middle is, its size, how far it is turned, its
/// colour, which light that follows, and part of the texture.
#[allow(clippy::too_many_arguments)]
unsafe extern "system" fn draw(
    name: u64,
    dictionary: u64,
    x: f32,
    y: f32,
    width: f32,
    height: f32,
    turn: f32,
    red: u32,
    green: u32,
    blue: u32,
    alpha: u32,
    light: u32,
    u0: f32,
    v0: f32,
    u1: f32,
    v1: f32,
) {
    // SAFETY: the title's function with the title's arguments but for the
    // sprite's place, and its render target, which the same thread sets.
    unsafe {
        let base = BASE.load(Ordering::Relaxed);
        let original: Draw = std::mem::transmute(base + DRAW);
        let to_screen = ((base + TARGET) as *const u32).read_volatile() == 0;
        let share = f32::from_bits(SHARE.load(Ordering::Relaxed));
        let x = match name {
            crate::arcade_sight::HOLE if to_screen => crate::arcade_sight::hole(x, y, share),
            _ => x,
        };
        if name == crate::arcade_sight::SIGHT && to_screen {
            crate::arcade_sight::seen(x, y);
        }
        let kind = SPRITES
            .iter()
            .find(|s| s.0 == name)
            .filter(|_| to_screen)
            .map(|s| s.1);
        let Some(kind) = kind else {
            original(
                name, dictionary, x, y, width, height, turn, red, green, blue, alpha, light, u0,
                v0, u1, v1,
            );
            return;
        };
        let edges = EDGES.load(Ordering::Relaxed);
        if kind == Around && edges && (x - 0.5).abs() < 0.002 && (width - 1.0).abs() < 0.01 {
            for (x, width, from, to) in around(share) {
                let (u0, u1) = (u0 + (u1 - u0) * from, u0 + (u1 - u0) * to);
                original(
                    name, dictionary, x, y, width, height, turn, red, green, blue, alpha, light,
                    u0, v0, u1, v1,
                );
            }
            return;
        }
        let width = if kind == Wide { height * LOGO } else { width };
        let (x, width) = SEEN.lock().unwrap_or_else(|e| e.into_inner()).placed(
            kind,
            x,
            width,
            share,
            edges,
            since(),
        );
        if kind == Surround {
            for (x, width) in beside(x, width, share).into_iter().flatten() {
                // A part of its own that lets nothing through (its rim may).
                original(
                    name, dictionary, x, 0.5, width, 1.0, 0.0, 0, 0, 0, alpha, light, 0.05, 0.05,
                    0.06, 0.06,
                );
            }
        }
        original(
            name, dictionary, x, y, width, height, turn, red, green, blue, alpha, light, u0, v0,
            u1, v1,
        );
    }
}

/// Whether Street Trash III's HUD was up in the last two seconds.
pub fn street_is_played() -> bool {
    since() - SEEN.lock().unwrap_or_else(|e| e.into_inner()).hud[STREET] < 2.0
}

/// For a screen of whose width 16:9 takes `share`; `edges`: the HUD is at the
/// screen's edges.
pub fn install(base: usize, share: f32, edges: bool) -> Result<(), larp_loader::DetourError> {
    BASE.store(base, Ordering::Relaxed);
    SHARE.store(share.to_bits(), Ordering::Relaxed);
    EDGES.store(edges, Ordering::Relaxed);
    // SAFETY: a whole instruction of the image whose hash was checked; the
    // hook has the signature of the function it stands in for.
    unsafe {
        larp_loader::call_site(
            base + DRAW_SITE,
            &call_code(DRAW_SITE, DRAW),
            draw as *const () as usize,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Around, BUCK, Count, DRAW, DRAW_SITE, Frame, Hud, Inside, JACKERS, LOGO, Page, Right,
        SPRITES, STREET, Seen, Shared, Surround, Wide, around, beside,
    };
    use crate::hud_center::call_code;

    const SCREENS: [f32; 4] = [64.0 / 27.0, 43.0 / 18.0, 32.0 / 9.0, 48.0 / 9.0];

    fn near(a: (f32, f32), b: (f32, f32)) -> bool {
        (a.0 - b.0).abs() < 1e-4 && (a.1 - b.1).abs() < 1e-4
    }

    #[test]
    fn a_games_hud_stands_in_the_middle_as_at_16_by_9() {
        // Middle and width at 16:9: a face, a bar, the clock, a weapon.
        for screen in SCREENS {
            let share = 16.0 / 9.0 / screen;
            for (x, width) in [
                (0.02, 0.035),
                (0.18, 0.26),
                (0.5, 0.07),
                (0.92, 0.13),
                (0.985, 0.03),
            ] {
                let mut seen = Seen::NOTHING;
                let got = seen.placed(Hud(STREET), x * share, width * share, share, false, 5.0);
                assert!(
                    near(got, ((1.0 - share) / 2.0 + x * share, width * share)),
                    "{screen} {x}: {got:?}"
                );
            }
        }
    }

    #[test]
    fn what_else_may_use_a_texture_moves_only_with_the_hud() {
        let mut seen = Seen::NOTHING;
        assert_eq!(
            seen.placed(Shared(JACKERS), 0.4, 0.02, 0.5, false, 5.0).0,
            0.4
        );
        seen.placed(Hud(JACKERS), 0.07, 0.1, 0.5, false, 6.0);
        assert_eq!(
            seen.placed(Shared(JACKERS), 0.4, 0.02, 0.5, false, 6.1).0,
            0.65
        );
        assert_eq!(
            seen.placed(Shared(STREET), 0.4, 0.02, 0.5, false, 6.1).0,
            0.4,
            "another game's"
        );
        assert_eq!(
            seen.placed(Shared(JACKERS), 0.5, 0.2, 0.5, false, 6.1).0,
            0.5,
            "in the screen's middle"
        );
        assert_eq!(
            seen.placed(Shared(JACKERS), 0.8, 0.02, 0.5, false, 6.1).0,
            0.8
        );
        assert_eq!(
            seen.placed(Shared(JACKERS), 0.4, 0.02, 0.5, false, 7.0).0,
            0.4,
            "the HUD is gone"
        );
    }

    #[test]
    fn a_page_moves_only_when_all_of_it_is_at_the_left() {
        let show = |cards: [f32; 3]| {
            let mut seen = Seen::NOTHING;
            let mut shown = cards;
            for frame in 0..3 {
                shown = cards.map(|x| {
                    seen.placed(Page(BUCK), x, 0.1, 0.5, false, 5.0 + frame as f32 / 60.0)
                        .0
                });
            }
            shown
        };
        assert_eq!(show([0.125, 0.25, 0.375]), [0.375, 0.5, 0.625]);
        assert_eq!(show([0.375, 0.5, 0.625]), [0.375, 0.5, 0.625]);
        assert_eq!(show([0.25, 0.5, 0.75]), [0.25, 0.5, 0.75]);
        assert_eq!(show([0.1, 0.5, 0.9]), [0.1, 0.5, 0.9]);
    }

    #[test]
    fn a_frame_goes_around_the_middle() {
        let mut seen = Seen::NOTHING;
        assert!(near(
            seen.placed(Frame, 0.5, 1.0, 0.5, false, 5.0),
            (0.5, 0.5)
        ));
        assert!(
            near(seen.placed(Frame, 0.5, 0.5, 0.5, false, 5.0), (0.5, 0.5)),
            "one that has its width"
        );
        for screen in SCREENS {
            let share = 16.0 / 9.0 / screen;
            // The notes' sheet: as at 16:9, and black beside it.
            let (x, width) = seen.placed(Surround, 0.5, 1.0, share, false, 5.0);
            let [left, right] = beside(x, width, share).map(Option::unwrap);
            assert!((left.1 + width + right.1 - 1.0).abs() < 1e-4 && (width - share).abs() < 1e-4);
            // A picture of 2:1 at its own shape stays.
            assert!(near(
                seen.placed(Surround, 0.5, 2.0 / screen, share, false, 5.0),
                (0.5, 2.0 / screen)
            ));
        }
    }

    #[test]
    fn what_is_in_the_television_stands_in_it_as_at_16_by_9() {
        for screen in SCREENS {
            let share = 16.0 / 9.0 / screen;
            let room = (1.0 - share) / 2.0;
            for edges in [false, true] {
                let mut seen = Seen::NOTHING;
                // The kill streak and its number are placed right already...
                for kind in [Page(BUCK), Count] {
                    let streak = seen
                        .placed(kind, room + 0.76 * share, 0.05 * share, share, edges, 5.0)
                        .0;
                    assert!((streak - (room + 0.76 * share)).abs() < 1e-4);
                }
                // ...the shells, their number and the results' badges are not.
                for (kind, x, width) in [
                    (Inside, 0.21, 0.03),
                    (Inside, 0.33, 0.03),
                    (Count, 0.356, 0.02),
                    (Inside, 0.332, 0.07),
                    (Inside, 0.568, 0.06),
                ] {
                    let got = seen.placed(kind, x * share, width * share, share, edges, 5.01);
                    assert!(
                        near(got, (room + x * share, width * share)),
                        "{screen} {x}: {got:?}"
                    );
                }
                // The results' board, black on both its sides.
                let (x, width) = seen.placed(Surround, share / 2.0, share, share, edges, 5.0);
                assert!(
                    near((x, width), (0.5, share))
                        && beside(x, width, share).iter().all(Option::is_some)
                );
                // The pause menu's logo: half as wide as 16:9.
                assert!(near(
                    seen.placed(Wide, 0.5, 0.625 * LOGO, share, edges, 5.0),
                    (0.5, 0.5 * share)
                ));
            }
        }
    }

    #[test]
    fn beside_a_picture_of_another_shape_is_black() {
        // Its picture is 2:1.
        for screen in SCREENS {
            let [left, right] = beside(0.5, 2.0 / screen, 16.0 / 9.0 / screen).map(Option::unwrap);
            let edge = 0.5 - 1.0 / screen;
            assert!(near(left, (edge / 2.0, edge)) && near(right, (1.0 - edge / 2.0, edge)));
        }
        assert_eq!(beside(0.5, 1.125, 1.0), [None; 2]);
        assert_eq!(
            beside(0.5, 1.2, 0.5),
            [None; 2],
            "closer than the screen's edges"
        );
        assert_eq!(beside(0.3, 0.2, 0.5), [None; 2]);
    }

    #[test]
    fn the_list_names_each_once_and_the_call_is_the_titles() {
        let names: std::collections::HashSet<_> = SPRITES.iter().map(|s| s.0).collect();
        assert_eq!(names.len(), SPRITES.len());
        assert_eq!(call_code(DRAW_SITE, DRAW), [0xe8, 0x1f, 0xcc, 0x02, 0x00]);
    }

    #[test]
    fn at_the_edges_each_part_of_the_hud_goes_to_its_side() {
        for screen in SCREENS {
            let share = 16.0 / 9.0 / screen;
            let mut seen = Seen::NOTHING;
            // A face, the end of its bar, the clock, the gears, a weapon.
            for (x, side) in [
                (0.026, 0.0),
                (0.313, 0.0),
                (0.5, 0.5),
                (0.735, 1.0),
                (0.917, 1.0f32),
            ] {
                let got = seen
                    .placed(Hud(STREET), x * share, 0.02 * share, share, true, 5.0)
                    .0;
                assert!(
                    (got - (side * (1.0 - share) + x * share)).abs() < 1e-4,
                    "{screen} {x}: {got}"
                );
            }
            // The mark of saving is at the right edge; the middle's, else.
            let at = 1.0 - 0.0333 * share;
            assert_eq!(
                seen.placed(Right, at, 0.0667 * share, share, true, 5.0).0,
                at
            );
            let middle = seen.placed(Right, at, 0.0667 * share, share, false, 5.0).0;
            assert!((middle - (0.5 + share * (0.5 - 0.0333))).abs() < 1e-4);
        }
    }

    #[test]
    fn the_frame_goes_around_the_whole_screen_with_its_corners_as_they_are() {
        let mut seen = Seen::NOTHING;
        assert!(near(
            seen.placed(Around, 0.5, 1.0, 0.5, false, 5.0),
            (0.5, 0.5)
        ));
        for screen in SCREENS {
            let share = 16.0 / 9.0 / screen;
            let parts = around(share);
            let (mut at, mut shown) = (0.0, 0.0);
            for (i, (x, width, u0, u1)) in parts.into_iter().enumerate() {
                assert!((x - width / 2.0 - at).abs() < 1e-4 && (u0 - shown).abs() < 1e-4);
                (at, shown) = (x + width / 2.0, u1);
                // Corners and the middle's mark as at 16:9.
                assert!(i % 2 == 1 || (width - (u1 - u0) * share).abs() < 1e-4);
            }
            assert!((at - 1.0).abs() < 1e-4 && (shown - 1.0).abs() < 1e-4);
        }
    }
}
