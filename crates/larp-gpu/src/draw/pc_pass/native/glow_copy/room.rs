// SPDX-License-Identifier: GPL-3.0-or-later
//! Cobalt room_light::given for table 0, entry 50. Only the brightness of
//! rooms behind windows (byte 996) is adjusted, and only on our private copy.
use std::sync::{
    Mutex, MutexGuard, Once,
    atomic::{AtomicU64, Ordering::Relaxed},
};

const ROOM: usize = 996;
const LONG: u8 = 12;
const JUMP: f32 = 1.35;
const VIEWS: usize = 16;

fn jumps(a: f32, b: f32) -> bool {
    let (a, b) = (a.abs(), b.abs());
    if !a.is_finite() || !b.is_finite() {
        return a.is_finite() != b.is_finite();
    }
    a.max(b) >= 1e-4 && a.max(b) > JUMP * a.min(b)
}

#[derive(Clone, Copy)]
struct Exposure {
    frame: u64,
    bytes: usize,
    given: f32,
    other: u8,
}

impl Exposure {
    fn next(self, frame: u64, bytes: usize, now: f32) -> Self {
        if frame <= self.frame {
            return self;
        }
        if frame - self.frame <= 30
            && self.bytes == bytes
            && jumps(now, self.given)
            && self.other + 1 < LONG
        {
            Self {
                frame,
                other: self.other + 1,
                ..self
            }
        } else {
            Self {
                frame,
                bytes,
                given: now,
                other: 0,
            }
        }
    }
}

type History = Vec<([u32; 2], Exposure)>;
static HISTORY: Mutex<History> = Mutex::new(Vec::new());

// Serialize only the first new decision per viewport/frame through the page
// write and binding checks. Early returns drop this guard without publishing.
pub(super) struct Pending {
    held: MutexGuard<'static, History>,
    viewport: [u32; 2],
    input: f32,
    next: Exposure,
}

pub(super) fn prepare(viewport: [u32; 2], data: &mut [u8]) -> Option<Pending> {
    let frame = crate::frame::current();
    if frame == 0 {
        return None;
    }
    let bytes = data.len();
    let word = data.get_mut(ROOM..ROOM + 4)?;
    let input = f32::from_le_bytes(word.try_into().ok()?);
    let held = HISTORY.lock().unwrap_or_else(|e| e.into_inner());
    let previous = held.iter().find(|(size, _)| *size == viewport).map(|p| p.1);
    let next = previous.map_or(
        Exposure {
            frame,
            bytes,
            given: input,
            other: 0,
        },
        |old| old.next(frame, bytes, input),
    );
    word.copy_from_slice(&next.given.to_le_bytes());
    if previous.is_some_and(|old| frame <= old.frame) {
        return None;
    }
    Some(Pending {
        held,
        viewport,
        input,
        next,
    })
}

impl Pending {
    pub(super) fn commit(self) {
        let Self {
            mut held,
            viewport,
            input,
            next,
        } = self;
        if let Some((_, current)) = held.iter_mut().find(|(size, _)| *size == viewport) {
            *current = next;
        } else {
            if held.len() == VIEWS {
                held.remove(0);
            }
            held.push((viewport, next));
        }
        drop(held);

        static FIRST: Once = Once::new();
        static HOLDS: AtomicU64 = AtomicU64::new(0);
        FIRST.call_once(|| {
            tracing::info!(
                title_frame = next.frame,
                ?viewport,
                bytes = next.bytes,
                room_engine = input,
                room_given = next.given,
                "window brightness: active"
            );
        });
        if next.other != 0 {
            let count = HOLDS.fetch_add(1, Relaxed) + 1;
            if count <= 20 || count.is_power_of_two() {
                tracing::info!(
                    title_frame = next.frame,
                    ?viewport,
                    count,
                    consecutive = next.other,
                    room_engine = input,
                    room_given = next.given,
                    "window brightness: held"
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_flash_accepts_persistent_jump_on_twelfth_observation() {
        let first = Exposure {
            frame: 100,
            bytes: 2044,
            given: 1.0,
            other: 0,
        };
        let spike = first.next(101, 2044, 3.0);
        assert_eq!((spike.given, spike.other), (1.0, 1));
        assert_eq!(spike.next(101, 2044, 9.0).other, 1);
        assert_eq!(spike.next(100, 2044, 9.0).frame, 101);
        let mut value = spike.next(102, 2044, 1.1);
        assert_eq!((value.given, value.other), (1.1, 0));
        for n in 1..LONG {
            value = value.next(102 + u64::from(n), 2044, 3.0);
            assert_eq!((value.given, value.other), (1.1, n));
        }
        value = value.next(114, 2044, 3.0);
        assert_eq!((value.given, value.other), (3.0, 0));
        assert_eq!(value.next(115, 2044, 0.1).given, 3.0);
        assert_eq!(value.next(144, 2044, 0.1).given, 3.0);
        assert_eq!(value.next(145, 2044, 0.1).given, 0.1);
        assert_eq!(value.next(115, 2048, 0.1).given, 0.1);
    }

    #[test]
    fn cobalt_threshold_uses_magnitude_and_ignores_near_zero_noise() {
        assert!(!jumps(1.0, 1.35));
        assert!(jumps(1.351, 1.0));
        assert!(!jumps(-1.0, 1.1));
        assert!(!jumps(0.0, 0.00009));
        assert!(jumps(0.0, 0.0001));
        assert!(jumps(f32::NAN, 1.0));
        assert!(!jumps(f32::NAN, f32::INFINITY));
    }
}
