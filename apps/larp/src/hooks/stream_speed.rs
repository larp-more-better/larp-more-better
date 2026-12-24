//! Relax only the rising-band decision at high vehicle speed (`LARP_STREAM_SPEED_RULE`).
//!
//! The title's motion threshold is shared with other streaming policies and stays
//! untouched. Opt-in (`title` by default): `soft` allows rising bands up to 2/3
//! while VRAM pressure is 0 and the oldest queued DirectStorage read is at most
//! 25 ms old (never undoing an already-upgraded band on transient pressure);
//! `off` disables the motion demotion completely.
//!
//! Credit for the speed-limit idea goes to Jarvis-69, the Bogdy fork, and VODKA
//! (GPL-3.0-or-later).

use std::sync::OnceLock;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Rule {
    Title,
    Soft,
    Off,
}

impl Rule {
    fn parse(value: Option<&str>) -> Self {
        match value.map(str::trim) {
            Some(s) if s.eq_ignore_ascii_case("soft") => Self::Soft,
            Some(s) if s.eq_ignore_ascii_case("off") => Self::Off,
            _ => Self::Title,
        }
    }

    fn applies(self, wanted: u8, current: u8, at_speed: impl FnOnce() -> bool) -> bool {
        wanted > current && self != Self::Off && at_speed()
    }

    fn limit(
        self,
        wanted: u8,
        current: u8,
        large: bool,
        side: bool,
        pressure: u32,
        age_us: u64,
    ) -> u8 {
        if self == Self::Soft && pressure == 0 && age_us <= 25_000 {
            return wanted.min(if large { 3 } else { 2 });
        }
        let title = if !large {
            0
        } else if side {
            1
        } else {
            wanted.min(2)
        };
        // A transient backlog can postpone an upgrade, but must not undo
        // the preceding soft upgrade and force another load on recovery.
        if self == Self::Soft {
            title.max(current)
        } else {
            title
        }
    }
}

static MOTION: OnceLock<(usize, Rule)> = OnceLock::new();

fn driving(state: usize) -> (bool, bool) {
    // SAFETY: the exact build's mapped motion globals, naturally aligned.
    unsafe {
        let vehicle = ((state + 0x1D) as *const u8).read_volatile() == 1;
        let active = vehicle
            && ((state + 0x10) as *const f32).read_volatile()
                >= ((state + 0x30) as *const f32).read_volatile();
        (vehicle, active)
    }
}

extern "system" fn choose(wanted: u8, current: u8, object: usize) -> u32 {
    let Some(&(state, rule)) = MOTION.get() else {
        return u32::from(wanted);
    };
    if !rule.applies(wanted, current, || driving(state).1) {
        return u32::from(wanted);
    }
    // SAFETY: callers pass a resolved object or null. The original's
    // unordered comparison takes the large arm for a NaN.
    let large = object != 0
        && unsafe {
            let value = ((object + 0xC8) as *const f32).read_unaligned();
            value >= 7.0 || value.is_nan()
        };
    // SAFETY: the mapped motion state's direction flag.
    let side = large && unsafe { ((state + 0x20) as *const u8).read_volatile() != 0 };
    let (pressure, age) = if rule == Rule::Soft {
        (
            larp_hle::cardmem::pressure_level(),
            larp_hle::modules::dstorage::oldest_pending_us(),
        )
    } else {
        (0, 0)
    };
    u32::from(rule.limit(wanted, current, large, side, pressure, age))
}

pub(super) fn install(hash: &str, base: usize) {
    let rule = Rule::parse(std::env::var("LARP_STREAM_SPEED_RULE").ok().as_deref());
    if rule == Rule::Title {
        return;
    }
    let Some((f, m)) = larp_game::hooks::hooks(hash).and_then(|h| h.stream_speed.zip(h.mip_counts))
    else {
        tracing::warn!("stream speed: unknown motion rule for this build");
        return;
    };
    // SAFETY: build matched, before title startup. `replace` verifies the
    // complete entry prologue before patching. CL and DL are bands, R8 the
    // object; return the band in EAX since one caller forwards the full register.
    match unsafe { larp_loader::replace(base + f.rva, f.entry, choose as *const () as usize) } {
        Ok(()) => {
            let _ = MOTION.set((base + m.motion, rule));
            if rule == Rule::Soft {
                larp_hle::modules::dstorage::observe_queue_age();
            }
            tracing::info!(?rule, "stream speed: installed (LARP_STREAM_SPEED_RULE)");
        }
        Err(e) => tracing::warn!("stream speed: motion rule unchanged: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_and_non_rising_bands_preserve_the_title() {
        for value in [None, Some("title"), Some("1"), Some("unknown")] {
            assert_eq!(Rule::parse(value), Rule::Title);
        }
        assert_eq!(Rule::parse(Some(" soft ")), Rule::Soft);
        assert_eq!(Rule::parse(Some("OFF")), Rule::Off);
        for rule in [Rule::Title, Rule::Soft, Rule::Off] {
            assert!(!rule.applies(2, 3, || unreachable!()));
            assert!(!rule.applies(2, 2, || unreachable!()));
        }
        assert!(!Rule::Off.applies(3, 0, || true));
        assert!(!Rule::Soft.applies(3, 0, || false));
        assert!(Rule::Soft.applies(3, 0, || true));
        assert!(Rule::Title.applies(3, 0, || true));
    }

    #[test]
    fn soft_only_relaxes_a_healthy_queue_and_never_exceeds_demand() {
        for (large, side, title, soft) in [
            (false, false, 0, 2),
            (true, false, 2, 3),
            (true, true, 1, 3),
        ] {
            assert_eq!(Rule::Title.limit(3, 0, large, side, 0, 0), title);
            assert_eq!(Rule::Soft.limit(3, 0, large, side, 0, 25_000), soft);
            assert_eq!(Rule::Soft.limit(3, 0, large, side, 0, 25_001), title);
            assert_eq!(Rule::Soft.limit(3, 0, large, side, 1, 0), title);
            assert_eq!(Rule::Soft.limit(1, 0, large, side, 0, 0), 1);
        }
    }

    #[test]
    fn soft_keeps_band_two_when_a_three_request_meets_backlog_or_pressure() {
        for (large, side) in [(false, false), (true, true), (true, false)] {
            assert_eq!(Rule::Soft.limit(3, 2, large, side, 0, 25_001), 2);
            assert_eq!(Rule::Soft.limit(3, 2, large, side, 1, 0), 2);
        }
        assert_eq!(Rule::Soft.limit(3, 2, true, true, 0, 0), 3);
        assert_eq!(Rule::Title.limit(3, 2, false, false, 0, 0), 0);
    }

    #[test]
    fn vehicle_flag_and_inclusive_speed_threshold_are_both_required() {
        let mut state = [0u32; 13];
        let sample = |v: &[u32; 13]| driving(v.as_ptr() as usize);
        state[12] = 28f32.to_bits();
        state[4] = 28f32.to_bits();
        assert_eq!(sample(&state), (false, false));
        state[7] = 1 << 8;
        assert_eq!(sample(&state), (true, true));
        state[4] = 27.9f32.to_bits();
        assert_eq!(sample(&state), (true, false));
        state[4] = f32::NAN.to_bits();
        assert_eq!(sample(&state), (true, false));
    }
}
