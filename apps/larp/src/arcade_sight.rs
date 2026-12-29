//! The sight of Bang! For Your Buck, on a screen wider than 16:9.
//!
//! Its script moves the sight in shares of the whole screen, and keeps it
//! within shares of that. The game is seen in a television in the 16:9 middle,
//! so on a wider screen the sight goes too fast to the sides and leaves the
//! television. The script gets the stick turned as far as takes the sight
//! there at the speed it was measured to have in the title at 16:9, however
//! long a frame takes, and no farther than to where it stops at 16:9. Where the
//! sight is stays the script's own, and with it what a shot hits.
//!
//! The hole that a shot leaves in a stage's picture is kept inside of the
//! picture by the script, but of the picture as counted from the screen's left
//! edge: it is put where the sight was, inside of the picture that is seen.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

use crate::hud_center::{call_code, since};

/// `firstpersonshooter_hud_texture_reticule` and `_bullet`.
pub const SIGHT: u64 = 0x7a43_99ae_956a_bed3;
pub const HOLE: u64 = 0xd55b_6061_71d9_9032;

/// `(pad, control's name) -> 0 to 255`, 127 when let go, and its only call: in
/// the native scripts ask for it with.
const STICK: usize = 0x04be_b800;
const STICK_SITE: usize = 0x04bc_aa66;
/// The names of the controls that are the stick's ways to the sides, and up
/// and down.
const WAYS: [u32; 2] = [0x8eae_0b66, 0xd0d8_0fbd];
const LET_GO: i32 = 127;
const END: f32 = 127.0;

/// How far from the 16:9 picture's middle the sight goes, to the sides and up
/// and down, and how fast at the stick's end, in the picture's widths and
/// heights (a second); as measured in the title.
const REACH: [f32; 2] = [0.325, 0.375];
const FASTEST: f32 = 0.75;
/// What the script moves the sight by in a frame at the stick's end, in the
/// screen's widths and heights, until that is seen; as measured at 40 frames a
/// second.
const STEP: f32 = 0.025;

/// The stages' pictures at 16:9: the middles of the two above and of the one
/// below, and how far from there a hole may be.
const ABOVE: [f32; 2] = [0.3382, 0.6618];
const BELOW: [f32; 1] = [0.5];
const INSIDE: f32 = 0.1124;

/// The share of the screen's width that 16:9 takes (f32 bits).
static SHARE: AtomicU32 = AtomicU32::new(0);
/// Where [`STICK`] is loaded.
static ORIGINAL: AtomicUsize = AtomicUsize::new(0);

/// One of the sight's two ways.
#[derive(Clone, Copy)]
struct Way {
    /// Where it was drawn last.
    at: f32,
    /// How far the script moves it at the stick's end, and how far the stick
    /// was turned for its next picture.
    step: f32,
    turned: f32,
    /// What the stick was turned in too little so far, for being told in
    /// whole numbers, and will have been with the sight's next picture.
    owed: f32,
    next: f32,
}

impl Way {
    const NOTHING: Self = Self {
        at: 0.5,
        step: STEP,
        turned: 0.0,
        owed: 0.0,
        next: 0.0,
    };

    fn seen(&mut self, at: f32) {
        let step = (at - self.at) / self.turned;
        if self.turned.abs() > 0.03 && (STEP / 8.0..STEP * 4.0).contains(&step) {
            self.step = step;
        }
        (self.at, self.owed, self.turned) = (at, self.next, 0.0);
    }

    /// What the script gets for the stick at `stick`, with frames that take
    /// `frame` seconds, on a screen of which 16:9 takes `share` this way.
    fn stick(&mut self, stick: i32, reach: f32, share: f32, frame: f32) -> i32 {
        let turned = (stick - LET_GO) as f32;
        // Never faster than the script has it by itself.
        let slower = (FASTEST * frame / self.step).min(1.0) * share;
        let wanted = if turned == 0.0 {
            0.0
        } else {
            turned * slower + self.owed
        };
        // As far as it takes the sight to where it stops.
        let far = |to: f32| ((to - self.at) / self.step * END).clamp(-END, END);
        let (from, to) = (far(0.5 - reach * share), far(0.5 + reach * share));
        let whole = if wanted <= from || wanted >= to {
            self.next = 0.0;
            (if wanted <= from { from } else { to }).trunc()
        } else {
            self.next = wanted - wanted.round();
            wanted.round()
        };
        self.turned = whole / END;
        LET_GO + whole as i32
    }
}

struct Sight {
    ways: [Way; 2],
    /// When it was drawn last, and how long a frame takes.
    at: f32,
    frame: f32,
    /// Where the hole is, for which height, and when it was drawn last.
    hole: (f32, f32),
    hole_at: f32,
}

impl Sight {
    const NOTHING: Self = Self {
        ways: [Way::NOTHING; 2],
        at: f32::MIN,
        frame: 0.0,
        hole: (0.0, 0.0),
        hole_at: f32::MIN,
    };
    /// How long what was seen counts, in seconds.
    const LATELY: f32 = 0.25;

    fn seen(&mut self, x: f32, y: f32, now: f32) {
        let frame = now - self.at;
        self.frame = if frame >= Self::LATELY {
            0.0
        } else if self.frame == 0.0 {
            frame
        } else {
            // Evened out: neither the clock nor the frames are steady.
            self.frame + (frame - self.frame) * 0.1
        };
        self.at = now;
        self.ways[0].seen(x);
        self.ways[1].seen(y);
    }

    /// What the script gets for the stick at `stick`, to the sides (0) or up
    /// and down (1).
    fn stick(&mut self, way: usize, stick: i32, share: f32, now: f32) -> i32 {
        if now - self.at >= Self::LATELY || self.frame <= 0.0 {
            return stick;
        }
        self.ways[way].stick(stick, REACH[way], [share, 1.0][way], self.frame)
    }

    /// Where the hole belongs that the script puts at `x`, `y`.
    fn hole(&mut self, x: f32, y: f32, share: f32, now: f32) -> f32 {
        if now - self.hole_at >= Self::LATELY || y != self.hole.1 {
            let pictures: &[f32] = if y < 0.5 { &ABOVE } else { &BELOW };
            let far = |middle: &f32| (x / share - middle).abs();
            let middle = pictures
                .iter()
                .copied()
                .min_by(|a, b| far(a).total_cmp(&far(b)))
                .unwrap_or(0.5);
            let middle = (1.0 - share) / 2.0 + middle * share;
            let sight = self.ways[0].at;
            self.hole = (
                sight.clamp(middle - INSIDE * share, middle + INSIDE * share),
                y,
            );
        }
        self.hole_at = now;
        self.hole.0
    }
}

static STATE: Mutex<Sight> = Mutex::new(Sight::NOTHING);

/// Tells that the sight is drawn at `x`, `y`.
pub fn seen(x: f32, y: f32) {
    STATE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .seen(x, y, since());
}

/// Where the hole belongs that the script draws at `x`, `y`.
pub fn hole(x: f32, y: f32, share: f32) -> f32 {
    STATE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .hole(x, y, share, since())
}

/// In place of the title's call.
unsafe extern "system" fn stick(pad: u32, control: u32) -> i32 {
    // SAFETY: the title's function with the title's arguments.
    let turned = unsafe {
        let original: unsafe extern "system" fn(u32, u32) -> i32 =
            std::mem::transmute(ORIGINAL.load(Ordering::Relaxed));
        original(pad, control)
    };
    let Some(way) = WAYS.iter().position(|&way| way == control) else {
        return turned;
    };
    let share = f32::from_bits(SHARE.load(Ordering::Relaxed));
    STATE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .stick(way, turned, share, since())
}

/// For a screen of whose width 16:9 takes `share`.
pub fn install(base: usize, share: f32) -> Result<(), larp_loader::DetourError> {
    SHARE.store(share.to_bits(), Ordering::Relaxed);
    ORIGINAL.store(base + STICK, Ordering::Relaxed);
    // SAFETY: a whole instruction of the image whose hash was checked; the
    // hook has the signature of the function it stands in for.
    unsafe {
        larp_loader::call_site(
            base + STICK_SITE,
            &call_code(STICK_SITE, STICK),
            stick as *const () as usize,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{FASTEST, LET_GO, REACH, STEP, STICK, STICK_SITE, Sight};
    use crate::hud_center::call_code;

    const SCREENS: [f32; 4] = [64.0 / 27.0, 43.0 / 18.0, 32.0 / 9.0, 48.0 / 9.0];

    /// The script: asks twice for each way, moves the sight by `step`, keeps it
    /// on its part of the screen, and draws it. Gives its place after each
    /// frame, both ways as shares of the 16:9 picture.
    fn play(share: f32, step: impl Fn(f32) -> f32, frames: &[(f32, i32)]) -> Vec<[f32; 2]> {
        let (mut sight, mut at, mut now) = (Sight::NOTHING, [0.5f32; 2], 5.0);
        sight.seen(at[0], at[1], now);
        now += frames[0].0;
        sight.seen(at[0], at[1], now);
        let mut places = Vec::new();
        for &(frame, turned) in frames {
            now += frame;
            for way in 0..2 {
                let mut ask = || sight.stick(way, turned, share, now - 0.002);
                assert_eq!(ask(), ask());
                let moved = (ask() - LET_GO) as f32 / 127.0 * step(frame);
                at[way] = (at[way] + moved).clamp(0.5 - REACH[way], 0.5 + REACH[way]);
            }
            sight.seen(at[0], at[1], now);
            places.push([0.5 + (at[0] - 0.5) / share, at[1]]);
        }
        places
    }

    #[test]
    fn it_goes_and_stops_as_at_16_by_9() {
        // To one end, back to the other, and slowly to the middle; at steady
        // and at uneven frames, whether the script moves the sight by the
        // frame or by the time.
        let turns = [
            (0.9, 254),
            (1.3, 0),
            (0.3, 127),
            (1.5, 160),
            (1.0, 131),
            (0.4, 100),
        ];
        for (rate, uneven) in [30.0, 40.0, 60.0, 120.0, 165.0f32]
            .into_iter()
            .flat_map(|r| [(r, 0.0), (r, 0.2)])
        {
            let mut frames = Vec::new();
            for (time, turned) in turns {
                frames.extend(
                    (0..(time * rate) as i32)
                        .map(|i| ((1.0 + uneven * (i % 3 - 1) as f32) / rate, turned)),
                );
            }
            for screen in SCREENS {
                let share = 16.0 / 9.0 / screen;
                for played in [
                    play(share, |_| STEP, &frames),
                    play(share, |frame| frame, &frames),
                ] {
                    let mut title = [0.5f32; 2];
                    for (i, (&(frame, turned), at)) in frames.iter().zip(played).enumerate() {
                        for way in 0..2 {
                            let moved = (turned - LET_GO) as f32 / 127.0 * FASTEST * frame;
                            title[way] =
                                (title[way] + moved).clamp(0.5 - REACH[way], 0.5 + REACH[way]);
                            let (at, title) = (at[way], title[way]);
                            let told = format!("{screen}, {rate} {uneven}, {i}: {at} and {title}");
                            // Behind by about a frame's way at most.
                            assert!((at - title).abs() < 0.03 + uneven * 0.1, "{told}");
                            assert!((at - 0.5).abs() < REACH[way] + 0.01, "{told}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn the_stick_is_left_alone_without_the_sight() {
        let mut sight = Sight::NOTHING;
        assert_eq!(sight.stick(0, 254, 0.5, 5.0), 254);
        sight.seen(0.5, 0.5, 5.0);
        sight.seen(0.5, 0.5, 5.025);
        assert_eq!(
            [0, 1].map(|way| sight.stick(way, 254, 0.5, 5.03)),
            [127 + 48, 127 + 95]
        );
        assert_eq!(sight.stick(0, LET_GO, 0.5, 5.03), LET_GO);
        assert_eq!(sight.stick(0, 254, 0.5, 5.5), 254, "a menu");
    }

    #[test]
    fn a_hole_stays_in_the_picture_that_was_shot() {
        // The sight, and where the script puts the hole; the first two as
        // recorded at 32:9.
        for (at, x, y, want) in [
            (0.4002, 0.2253, 0.2888, 0.4002),
            (0.4127, 0.2253, 0.3234, 0.4127),
            (0.6, 0.3871, 0.3, 0.6),
            (0.45, 0.3062, 0.7, 0.45),
            (0.36, 0.2253, 0.3, 0.3629),
        ] {
            let mut sight = Sight::NOTHING;
            sight.seen(at, y, 5.0);
            assert!((sight.hole(x, y, 0.5, 5.01) - want).abs() < 2e-4, "{at}");
            // The sight goes on, the hole does not.
            sight.seen(at + 0.1, y, 5.02);
            assert!((sight.hole(x, y, 0.5, 5.03) - want).abs() < 2e-4);
        }
    }

    #[test]
    fn the_call_is_the_titles() {
        assert_eq!(call_code(STICK_SITE, STICK), [0xe8, 0x95, 0x0d, 0x02, 0x00]);
    }
}
