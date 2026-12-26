//! The walkers of Street Trash III's intro, on a screen wider than 16:9.
//!
//! Before the shutter opens, a pack of zombies walks past it, out of the
//! picture on the right. As soon as the last one has left a picture of 16:9
//! the script deletes them all, which a wider screen shows. Here they are
//! deleted when the last one has left the whole screen: until then they walk
//! on, as they do in the title.
//!
//! Only peds of the game's three zombies are kept, only when it is a script
//! that deletes them, and only while the game's HUD is not up: those killed in
//! the game go when the title says so.

use std::cell::Cell;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::hud_center::{call_code, since};

/// `(ped, how) -> whether it goes`: queues a ped for its deletion at the end of
/// the frame, from any thread; once queued, it is refused.
const DELETE: usize = 0x00cd_e330;
const DELETE_CODE: [u8; 8] = [0x56, 0x48, 0x83, 0xec, 0x20, 0x48, 0x89, 0xce];
/// `(ped) -> whether it went`: a script's deletion of a ped, which comes to
/// [`DELETE`], and its call where the scripts' commands are carried out.
const BY_SCRIPT: usize = 0x01a2_3380;
const BY_SCRIPT_SITE: usize = 0x05ab_eeca;

/// The peds' pool; in it where they are, how large one is, and for each a word
/// with the bits of [`TURN`], which change with each new ped in the place,
/// and those that say it is free.
const POOL: usize = 0x0abb_6918;
const SIZE: usize = 0x08;
const WORDS: usize = 0x28;
const FREE: usize = 0x30;
const TURN: u32 = 0x07fe_0000;
/// In a ped, its model; in that, the name's hash.
const MODEL: usize = 0x20;
const NAME: usize = 0x60;
/// `ag_beuz_f_00`, `ag_beuz_m_00`, `ag_beuz_m_01`.
const ZOMBIES: [u64; 3] = [
    0xcf33_e815_0110_e5c8,
    0xfbc0_6c02_c606_0292,
    0x45ab_7e76_4ce6_74a0,
];

/// How long the last one takes for as much of the screen as 16:9 has on one
/// side of its middle, and a little more, in seconds (2.7 by a recording).
const WALK: f32 = 3.2;
/// The pack is ten.
const MOST: usize = 32;

static BASE: AtomicUsize = AtomicUsize::new(0);
static DELETE_ORIG: AtomicUsize = AtomicUsize::new(0);
/// The seconds they are kept (f32 bits).
static KEEP: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

thread_local! {
    /// Whether a script's deletion runs on this thread.
    static SCRIPTS: Cell<bool> = const { Cell::new(false) };
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Kept {
    ped: usize,
    /// Its [`TURN`] bits.
    turn: u32,
    until: f32,
}

static KEPT: Mutex<Vec<Kept>> = Mutex::new(Vec::new());
/// How many those are, to be asked without the lock.
static COUNT: AtomicUsize = AtomicUsize::new(0);

/// How long the walkers are kept on a screen of whose width 16:9 takes `share`.
fn keep(share: f32) -> f32 {
    WALK * (1.0 / share - 1.0)
}

/// The [`TURN`] bits of the ped's place in the pool while one is in it.
///
/// # Safety
/// `pool` is the title's pool of peds, or laid out as it.
unsafe fn turn(pool: usize, ped: usize) -> Option<u32> {
    // SAFETY: as this function's contract; the place is one of the pool's.
    unsafe {
        let word = |at: usize| (at as *const usize).read_unaligned();
        let half = |at: usize| (at as *const u32).read_unaligned();
        let from = if pool == 0 { 0 } else { word(pool) };
        if from == 0 || ped < from {
            return None;
        }
        let (size, many) = (half(pool + SIZE) as usize, half(pool + SIZE + 4) as usize);
        if size == 0 || !(ped - from).is_multiple_of(size) || (ped - from) / size >= many {
            return None;
        }
        let state = half(word(pool + WORDS) + (ped - from) / size * 4);
        (!state & half(pool + FREE) == 0).then_some(state & TURN)
    }
}

/// Whether the ped is one of the game's zombies.
///
/// # Safety
/// It is a ped of the title's.
unsafe fn is_zombie(ped: usize) -> bool {
    // SAFETY: as this function's contract; a ped has a model or none.
    unsafe {
        let model = ((ped + MODEL) as *const usize).read_unaligned();
        model != 0 && ZOMBIES.contains(&((model + NAME) as *const u64).read_unaligned())
    }
}

fn kept() -> std::sync::MutexGuard<'static, Vec<Kept>> {
    KEPT.lock().unwrap_or_else(|e| e.into_inner())
}

/// Takes out those whose time is over.
fn over(kept: &mut Vec<Kept>, now: f32) -> Vec<Kept> {
    let (over, rest) = kept.iter().partition(|k| now >= k.until);
    *kept = rest;
    over
}

type Delete = unsafe extern "system" fn(usize, usize) -> u8;

unsafe extern "system" fn delete(ped: usize, how: usize) -> u8 {
    // SAFETY: the title's ped, at its calls; its pool is up when it has one.
    unsafe {
        if COUNT.load(Ordering::Acquire) != 0 && kept().iter().any(|k| k.ped == ped) {
            return 0; // it is to go already
        }
        if SCRIPTS.get() && is_zombie(ped) && !crate::arcade::street_is_played() {
            let pool = ((BASE.load(Ordering::Relaxed) + POOL) as *const usize).read_volatile();
            if let Some(turn) = turn(pool, ped) {
                let mut kept = kept();
                if kept.len() < MOST {
                    kept.push(Kept {
                        ped,
                        turn,
                        until: since() + f32::from_bits(KEEP.load(Ordering::Relaxed)),
                    });
                    COUNT.store(kept.len(), Ordering::Release);
                    return 1;
                }
            }
        }
        let original: Delete = std::mem::transmute(DELETE_ORIG.load(Ordering::Acquire));
        original(ped, how)
    }
}

unsafe extern "system" fn by_script(ped: usize) -> u8 {
    // SAFETY: the title's function with its argument, at its call.
    unsafe {
        let original: unsafe extern "system" fn(usize) -> u8 =
            std::mem::transmute(BASE.load(Ordering::Relaxed) + BY_SCRIPT);
        SCRIPTS.set(true);
        let went = original(ped);
        SCRIPTS.set(false);
        went
    }
}

/// Once a frame, on the title's update thread: those that have left go.
pub fn frame() {
    if COUNT.load(Ordering::Acquire) == 0 {
        return;
    }
    let gone = {
        let mut kept = kept();
        let gone = over(&mut kept, since());
        COUNT.store(kept.len(), Ordering::Release);
        gone
    };
    // SAFETY: the pool is the title's; a ped is deleted only if it is the one
    // that was kept still, by the title's function.
    unsafe {
        let pool = ((BASE.load(Ordering::Relaxed) + POOL) as *const usize).read_volatile();
        let original: Delete = std::mem::transmute(DELETE_ORIG.load(Ordering::Acquire));
        for k in gone {
            if turn(pool, k.ped) == Some(k.turn) && is_zombie(k.ped) {
                original(k.ped, 0);
            }
        }
    }
}

/// For a screen of whose width 16:9 takes `share`, before the title runs.
pub fn install(base: usize, share: f32) -> Result<(), larp_loader::DetourError> {
    BASE.store(base, Ordering::Relaxed);
    KEEP.store(keep(share).to_bits(), Ordering::Relaxed);
    // SAFETY: whole instructions of the image whose hash was checked, without
    // a relative branch or operand; the hooks have the signatures of the
    // functions they stand in for.
    unsafe {
        larp_loader::detour(
            base + DELETE,
            &DELETE_CODE,
            &[],
            delete as *const () as usize,
            &DELETE_ORIG,
        )?;
        larp_loader::call_site(
            base + BY_SCRIPT_SITE,
            &call_code(BY_SCRIPT_SITE, BY_SCRIPT),
            by_script as *const () as usize,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn they_are_kept_until_they_have_left_the_screen() {
        let share = |width: f32, height: f32| 16.0 / 9.0 / (width / height);
        // By a recording on 3840 by 1080 the last one is gone after 2.65 s.
        assert!((keep(share(3840.0, 1080.0)) - 3.2).abs() < 1e-3);
        for (width, height) in [
            (2560.0, 1080.0),
            (3440.0, 1440.0),
            (5120.0, 1440.0),
            (5760.0, 1080.0),
        ] {
            let beside = (width / height) / (16.0 / 9.0) - 1.0;
            assert!(
                keep(share(width, height)) > 2.65 * beside,
                "{width} {height}"
            );
        }
        assert!(keep(1.0).abs() < 1e-6);
    }

    #[test]
    fn a_place_in_the_pool_is_told_from_a_new_ped_in_it() {
        let peds = [0u8; 4 * 0x40];
        let from = peds.as_ptr() as usize;
        let mut words = [0x0006_0001u32, 0x0008_0001, 0x0008_0000, 0x0002_0001];
        let at = words.as_ptr() as usize;
        let mut pool = [0u8; 0x38];
        let mut put = |at: usize, bytes: &[u8]| pool[at..at + bytes.len()].copy_from_slice(bytes);
        put(0, &from.to_le_bytes());
        put(SIZE, &0x40u32.to_le_bytes());
        put(SIZE + 4, &4u32.to_le_bytes());
        put(WORDS, &at.to_le_bytes());
        put(FREE, &1u32.to_le_bytes());
        let pool = pool.as_ptr() as usize;
        // SAFETY: laid out as the title's.
        let turn = |ped: usize| unsafe { turn(pool, ped) };
        assert_eq!(
            (turn(from), turn(from + 0x40)),
            (Some(0x0006_0000), Some(0x0008_0000))
        );
        assert_eq!(turn(from + 0x80), None, "free");
        assert_eq!(
            (turn(from + 0x100), turn(from + 0x20), turn(from - 0x40)),
            (None, None, None),
            "not of the pool"
        );
        // SAFETY: no pool yet.
        assert_eq!(unsafe { super::turn(0, from) }, None);
        words[0] = 0x000a_0001;
        std::hint::black_box(&words);
        assert_ne!(turn(from), Some(0x0006_0000), "another ped");
    }

    #[test]
    fn only_the_three_zombies_are_kept() {
        let ped_of = |name: u64| {
            let mut model = [0u64; 16];
            model[NAME / 8] = name;
            let model = Box::leak(Box::new(model));
            let mut ped = [0usize; 8];
            ped[MODEL / 8] = model.as_ptr() as usize;
            Box::leak(Box::new(ped)).as_ptr() as usize
        };
        // SAFETY: laid out as the title's.
        unsafe {
            assert!(ZOMBIES.iter().all(|&name| is_zombie(ped_of(name))));
            assert!(
                !is_zombie(ped_of(0xf5f0_e89d_cd50_05da)),
                "a fighter of another game"
            );
            assert!(
                !is_zombie(Box::leak(Box::new([0usize; 8])).as_ptr() as usize),
                "without a model"
            );
        }
    }

    #[test]
    fn each_goes_once_when_its_time_is_over() {
        let one = |ped, until| Kept {
            ped,
            turn: 0,
            until,
        };
        let mut kept = vec![one(1, 5.0), one(2, 6.0), one(3, 5.0)];
        assert_eq!(over(&mut kept, 4.9), []);
        assert_eq!(over(&mut kept, 5.0), [one(1, 5.0), one(3, 5.0)]);
        assert_eq!(kept, [one(2, 6.0)]);
    }

    #[test]
    fn the_call_is_the_titles() {
        assert_eq!(
            call_code(BY_SCRIPT_SITE, BY_SCRIPT),
            [0xe8, 0xb1, 0x44, 0xf6, 0xfb]
        );
    }
}
