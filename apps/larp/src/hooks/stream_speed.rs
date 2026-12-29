//! Relax only the rising-band decision at high vehicle speed (`LARP_STREAM_SPEED_RULE`).
//!
//! The title's motion threshold is shared with other streaming policies and stays
//! untouched. Opt-in (`title` by default): `soft` allows rising bands up to 2/3
//! while VRAM pressure is 0, VRAM usage has headroom below 87% of the active
//! budget (holding `title.max(current)` through 93%, returning to the plain
//! title rule above 93%, and requiring 5 s continuously at or below 91% before
//! reopening), and the oldest queued DirectStorage read is at most 25 ms old;
//! `off` disables the motion demotion completely.
//!
//! Credit for the speed-limit idea goes to Jarvis-69, the Bogdy fork, and VODKA
//! (GPL-3.0-or-later); proactive VRAM margin and hysteresis suggested by
//! TONY112TONY.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

const OPEN_PERMILLE: u32 = 870;
const HOLD_PERMILLE: u32 = 910;
const PLAIN_PERMILLE: u32 = 930;
const REOPEN_COOLDOWN_MS: u64 = 5_000;
const MAX_QUEUE_AGE_US: u64 = 25_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Rule {
    Title,
    Soft,
    Off,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Headroom {
    Allow,
    Hold,
    Plain,
}

/// Lock-free VRAM headroom gate with recovery hysteresis.
///
/// Encoding:
/// - `0`: open (not locked out by recent >91% VRAM usage or active pressure).
/// - `1`: closed, recovery timer not started (usage still >91% or pressure >0).
/// - `t >= 2`: closed, usage has been `<= 91%` with `pressure == 0` since `(t - 2)` ms.
struct VramGate(AtomicU64);

impl VramGate {
    const OPEN: u64 = 0;
    const CLOSED_HOT: u64 = 1;
    const SINCE_OFFSET: u64 = 2;

    const fn new() -> Self {
        Self(AtomicU64::new(Self::OPEN))
    }

    fn observe(&self, permille: Option<u32>, pressure: u32, now_ms: u64) -> Headroom {
        let Some(pm) = permille else {
            return if pressure == 0 {
                Headroom::Allow
            } else {
                Headroom::Hold
            };
        };
        if pm > PLAIN_PERMILLE {
            self.0.store(Self::CLOSED_HOT, Ordering::Relaxed);
            return Headroom::Plain;
        }
        if pm > HOLD_PERMILLE || pressure != 0 {
            self.0.store(Self::CLOSED_HOT, Ordering::Relaxed);
            return Headroom::Hold;
        }
        let state = self.0.load(Ordering::Relaxed);
        if state != Self::OPEN {
            if state == Self::CLOSED_HOT {
                self.0
                    .store(now_ms.saturating_add(Self::SINCE_OFFSET), Ordering::Relaxed);
                return Headroom::Hold;
            }
            let since = state - Self::SINCE_OFFSET;
            if now_ms.saturating_sub(since) < REOPEN_COOLDOWN_MS {
                return Headroom::Hold;
            }
            self.0.store(Self::OPEN, Ordering::Relaxed);
        }
        if pm < OPEN_PERMILLE {
            Headroom::Allow
        } else {
            Headroom::Hold
        }
    }
}

static VRAM_GATE: VramGate = VramGate::new();
static GATE_EPOCH: OnceLock<Instant> = OnceLock::new();

fn gate_now_ms() -> u64 {
    GATE_EPOCH.get_or_init(Instant::now).elapsed().as_millis() as u64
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
        headroom: Headroom,
        age_us: u64,
    ) -> u8 {
        if self == Self::Soft && headroom == Headroom::Allow && age_us <= MAX_QUEUE_AGE_US {
            return wanted.min(if large { 3 } else { 2 });
        }
        let title = if !large {
            0
        } else if side {
            1
        } else {
            wanted.min(2)
        };
        // A transient backlog or mid-band VRAM margin postpones an upgrade
        // without undoing an already-upgraded band; above 93% budget usage
        // return to the plain title rule so VRAM can drop.
        if self == Self::Soft && headroom != Headroom::Plain {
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
    let (headroom, age) = if rule == Rule::Soft {
        let pressure = larp_hle::cardmem::pressure_level();
        let permille = larp_hle::cardmem::budget_usage_permille();
        (
            VRAM_GATE.observe(permille, pressure, gate_now_ms()),
            larp_hle::modules::dstorage::oldest_pending_us(),
        )
    } else {
        (Headroom::Plain, 0)
    };
    u32::from(rule.limit(wanted, current, large, side, headroom, age))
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
                let _ = GATE_EPOCH.set(Instant::now());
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
            assert_eq!(
                Rule::Title.limit(3, 0, large, side, Headroom::Allow, 0),
                title
            );
            assert_eq!(
                Rule::Soft.limit(3, 0, large, side, Headroom::Allow, MAX_QUEUE_AGE_US),
                soft
            );
            assert_eq!(
                Rule::Soft.limit(3, 0, large, side, Headroom::Allow, MAX_QUEUE_AGE_US + 1),
                title
            );
            assert_eq!(
                Rule::Soft.limit(3, 0, large, side, Headroom::Hold, 0),
                title
            );
            assert_eq!(
                Rule::Soft.limit(3, 0, large, side, Headroom::Plain, 0),
                title
            );
            assert_eq!(Rule::Soft.limit(1, 0, large, side, Headroom::Allow, 0), 1);
        }
    }

    #[test]
    fn soft_holds_band_two_under_backlog_or_hold_and_drops_to_title_when_plain() {
        for (large, side, title) in [(false, false, 0), (true, true, 1), (true, false, 2)] {
            assert_eq!(
                Rule::Soft.limit(3, 2, large, side, Headroom::Allow, MAX_QUEUE_AGE_US + 1),
                2
            );
            assert_eq!(Rule::Soft.limit(3, 2, large, side, Headroom::Hold, 0), 2);
            assert_eq!(
                Rule::Soft.limit(3, 2, large, side, Headroom::Plain, 0),
                title
            );
        }
        assert_eq!(Rule::Soft.limit(3, 2, true, true, Headroom::Allow, 0), 3);
        assert_eq!(Rule::Title.limit(3, 2, false, false, Headroom::Allow, 0), 0);
    }

    #[test]
    fn vram_gate_enforces_margins_and_five_second_recovery_hysteresis() {
        let gate = VramGate::new();
        // Unknown VRAM budget falls back to pressure_level alone.
        assert_eq!(gate.observe(None, 0, 0), Headroom::Allow);
        assert_eq!(gate.observe(None, 1, 0), Headroom::Hold);

        // Below 87% opens; 87..=91% holds without tripping the 5 s lockout.
        assert_eq!(gate.observe(Some(869), 0, 100), Headroom::Allow);
        assert_eq!(gate.observe(Some(870), 0, 200), Headroom::Hold);
        assert_eq!(gate.observe(Some(910), 0, 300), Headroom::Hold);
        assert_eq!(gate.observe(Some(860), 0, 400), Headroom::Allow);

        // Crossing >91% closes and holds; >93% drops to plain title rule.
        assert_eq!(gate.observe(Some(911), 0, 1_000), Headroom::Hold);
        assert_eq!(gate.observe(Some(931), 0, 1_100), Headroom::Plain);

        // Dropping back to <=91% starts the 5 s recovery window.
        assert_eq!(gate.observe(Some(850), 0, 2_000), Headroom::Hold);
        assert_eq!(gate.observe(Some(850), 0, 6_999), Headroom::Hold);

        // A spike >91% mid-recovery resets the 5 s window.
        assert_eq!(gate.observe(Some(915), 0, 6_999), Headroom::Hold);
        assert_eq!(gate.observe(Some(850), 0, 7_000), Headroom::Hold);
        assert_eq!(gate.observe(Some(850), 0, 11_999), Headroom::Hold);

        // Full 5 s at <=91% reopens; if still in 87..=91% it stays Hold until <87%.
        assert_eq!(gate.observe(Some(890), 0, 12_000), Headroom::Hold);
        assert_eq!(gate.observe(Some(869), 0, 12_001), Headroom::Allow);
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
