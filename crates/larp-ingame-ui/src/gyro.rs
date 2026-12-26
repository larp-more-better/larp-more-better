//! Shared gyro configuration. F10, the launcher and startup use the same option
//! indices. Reads from the input worker neither allocate nor touch the filesystem.
use crate::SettingId;
use std::sync::{
    OnceLock,
    atomic::{AtomicU8, AtomicU32, AtomicU64, Ordering},
};

pub const VARS: [(SettingId, &str); 7] = [
    (SettingId::GyroMode, "LARP_GYRO_MODE"),
    (SettingId::GyroSpace, "LARP_GYRO_SPACE"),
    (SettingId::GyroSensitivityX, "LARP_GYRO_SENSITIVITY_X"),
    (SettingId::GyroSensitivityY, "LARP_GYRO_SENSITIVITY_Y"),
    (SettingId::GyroDeadzone, "LARP_GYRO_DEADZONE"),
    (SettingId::GyroTightening, "LARP_GYRO_TIGHTENING"),
    (SettingId::GyroTouchPause, "LARP_GYRO_TOUCH_PAUSE"),
];
macro_rules! sensitivity_stops {
    ($($whole:literal: [$($tenth:literal),*];)+) => {
        pub(crate) const SENSITIVITY_TOKENS: &[&str] = &[
            $(stringify!($whole), $(stringify!($tenth),)*)+
        ];
        pub(crate) const SENSITIVITY_LABELS: &[&str] = &[
            $(concat!(stringify!($whole), ".0×"), $(concat!(stringify!($tenth), "×"),)*)+
        ];
    };
}
sensitivity_stops!(
    0: [0.1, 0.2, 0.3, 0.4, 0.5, 0.6, 0.7, 0.8, 0.9];
    1: [1.1, 1.2, 1.3, 1.4, 1.5, 1.6, 1.7, 1.8, 1.9];
    2: [2.1, 2.2, 2.3, 2.4, 2.5, 2.6, 2.7, 2.8, 2.9];
    3: [3.1, 3.2, 3.3, 3.4, 3.5, 3.6, 3.7, 3.8, 3.9];
    4: [4.1, 4.2, 4.3, 4.4, 4.5, 4.6, 4.7, 4.8, 4.9];
    5: [5.1, 5.2, 5.3, 5.4, 5.5, 5.6, 5.7, 5.8, 5.9];
    6: [6.1, 6.2, 6.3, 6.4, 6.5, 6.6, 6.7, 6.8, 6.9];
    7: [7.1, 7.2, 7.3, 7.4, 7.5, 7.6, 7.7, 7.8, 7.9];
    8: [8.1, 8.2, 8.3, 8.4, 8.5, 8.6, 8.7, 8.8, 8.9];
    9: [9.1, 9.2, 9.3, 9.4, 9.5, 9.6, 9.7, 9.8, 9.9];
    10: [];
);
const FILTER: &[f32] = &[
    0., 0.1, 0.2, 0.3, 0.4, 0.5, 0.75, 1., 1.25, 1.5, 2., 2.5, 3., 4., 5., 7.5, 10.,
];

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GyroSettings {
    pub mode: u8,
    pub space: u8,
    /// Camera degrees per controller degree (horizontal and vertical).
    pub sensitivity: f32,
    pub sensitivity_y: f32,
    /// Both cutoffs are in degrees per second.
    pub deadzone: f32,
    pub tighten: f32,
    pub touch_pause: bool,
    /// Session-only edge identifier. Never written to the profile.
    pub calibration_request: u32,
}

struct Runtime {
    // One byte per setting, in VARS order; a reader sees a coherent snapshot.
    choices: AtomicU64,
    enabled_at_boot: bool,
    request: AtomicU32,
    status: AtomicU8,
}

pub fn choice_index(id: SettingId, text: &str) -> Option<u8> {
    let text = text.trim();
    if matches!(id, SettingId::GyroSensitivityX | SettingId::GyroSensitivityY) {
        return larp_settings_core::registry::gyro_sensitivity_index(text);
    }
    let canon = id.canon()?;
    if id == SettingId::GyroTouchPause {
        return larp_settings_core::toml::parse_tolerant_bool(text).map(u8::from);
    }
    let n = text.parse::<f32>().ok();
    canon
        .tokens
        .iter()
        .position(|t| {
            t.eq_ignore_ascii_case(text)
                || n.is_some_and(|n| t.parse::<f32>().is_ok_and(|v| (v - n).abs() < 1.0e-6))
        })
        .and_then(|i| i.try_into().ok())
}

impl Runtime {
    fn from_values(mut read: impl FnMut(&str) -> Option<String>) -> Self {
        let mut choices = 0u64;
        for (slot, (id, var)) in VARS.iter().copied().enumerate() {
            let i = read(var)
                .as_deref()
                .and_then(|text| choice_index(id, text))
                .unwrap_or_else(|| u8::try_from(id.spec().default).expect("gyro defaults fit in one byte"));
            choices |= u64::from(i) << (slot * 8);
        }
        Self {
            choices: AtomicU64::new(choices),
            enabled_at_boot: (choices as u8) != 0,
            request: AtomicU32::new(0),
            status: AtomicU8::new(0),
        }
    }

    fn set(&self, id: SettingId, index: u8) -> bool {
        let Some(slot) = VARS.iter().position(|(i, _)| *i == id) else {
            return false;
        };
        if usize::from(index) >= id.spec().options.len() {
            return false;
        }
        let shift = slot * 8;
        let _ = self
            .choices
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |v| {
                Some((v & !(0xffu64 << shift)) | (u64::from(index) << shift))
            });
        true
    }

    fn snapshot(&self) -> GyroSettings {
        let bits = self.choices.load(Ordering::Relaxed);
        let index = |slot: u32| (bits >> (slot * 8)) as u8;
        GyroSettings {
            mode: index(0),
            space: index(1),
            sensitivity: f32::from(index(2)) / 10.,
            sensitivity_y: f32::from(index(3)) / 10.,
            deadzone: FILTER[usize::from(index(4))],
            tighten: FILTER[usize::from(index(5))],
            touch_pause: index(6) != 0,
            calibration_request: self.request.load(Ordering::Acquire),
        }
    }

    fn calibrate(&self) {
        if !self.enabled_at_boot || self.snapshot().mode == 0 {
            return;
        }
        self.status.store(1, Ordering::Relaxed);
        self.request.fetch_add(1, Ordering::Release);
    }
}

fn runtime() -> &'static Runtime {
    static GYRO: OnceLock<Runtime> = OnceLock::new();
    GYRO.get_or_init(|| Runtime::from_values(|var| std::env::var(var).ok()))
}

pub fn gyro_settings() -> GyroSettings {
    runtime().snapshot()
}
pub fn enabled_at_boot() -> bool {
    runtime().enabled_at_boot
}
pub fn set_choice(id: SettingId, index: u8) -> bool {
    runtime().set(id, index)
}
pub(crate) fn request_calibration() {
    runtime().calibrate();
}

/// 0 idle, 1 sampling, 2 success, 3 no pad, 4 motion unavailable, 5 pad moved.
pub fn set_gyro_calibration_status(status: u8) {
    runtime().status.store(status, Ordering::Relaxed);
}
pub(crate) fn calibration_label() -> &'static str {
    if !enabled_at_boot() && gyro_settings().mode != 0 {
        return "Restart to enable";
    }
    match runtime().status.load(Ordering::Relaxed) {
        1 => "Hold still…",
        2 => "Calibrated · Retry",
        3 => "No controller · Retry",
        4 => "No motion · Retry",
        5 => "Moved · Retry",
        _ => "Calibrate",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_profile_is_off_and_uses_longshot_tuning_when_enabled() {
        let s = Runtime::from_values(|_| None);
        assert_eq!(
            s.snapshot(),
            GyroSettings {
                mode: 0,
                space: 0,
                sensitivity: 2.,
                sensitivity_y: 2.,
                deadzone: 0.,
                tighten: 1.5,
                touch_pause: true,
                calibration_request: 0
            }
        );
        assert!(!s.enabled_at_boot);
        s.calibrate();
        assert_eq!(s.snapshot().calibration_request, 0);
    }

    #[test]
    fn launcher_tokens_roundtrip_and_every_live_row_reaches_the_input_snapshot() {
        for &(id, var) in &VARS {
            for (i, &token) in id.canon().unwrap().tokens.iter().enumerate() {
                let boot = Runtime::from_values(|name| (name == var).then(|| token.to_owned()));
                let live = Runtime::from_values(|_| None);
                assert!(live.set(id, i as u8));
                let s = live.snapshot();
                assert_eq!(boot.snapshot(), s, "{id:?} = {token}");
                match id {
                    SettingId::GyroMode => assert_eq!(usize::from(s.mode), i),
                    SettingId::GyroSpace => assert_eq!(usize::from(s.space), i),
                    SettingId::GyroSensitivityX => {
                        assert_eq!(s.sensitivity, token.parse().unwrap())
                    }
                    SettingId::GyroSensitivityY => {
                        assert_eq!(s.sensitivity_y, token.parse().unwrap())
                    }
                    SettingId::GyroDeadzone => assert_eq!(s.deadzone, token.parse().unwrap()),
                    SettingId::GyroTightening => assert_eq!(s.tighten, token.parse().unwrap()),
                    SettingId::GyroTouchPause => assert_eq!(s.touch_pause, i == 1),
                    _ => unreachable!(),
                }
            }
            assert_eq!(choice_index(id, "bogus"), None);
        }
    }

    #[test]
    fn both_axes_accept_all_tenths_and_round_legacy_quarters() {
        for id in [SettingId::GyroSensitivityX, SettingId::GyroSensitivityY] {
            for tenth in 0..=100 {
                let token = (f64::from(tenth) / 10.).to_string();
                assert_eq!(id.canon().unwrap().tokens[usize::from(tenth)], token);
                assert_eq!(choice_index(id, &token), Some(tenth));
            }
            for (raw, wanted) in [("0.25", 3), ("0.75", 8), ("1.25", 13), ("1.75", 18)] {
                assert_eq!(choice_index(id, raw), Some(wanted));
            }
            assert_eq!(choice_index(id, "-0.1"), None);
            assert_eq!(choice_index(id, "10.1"), None);
        }
    }

    #[test]
    fn calibration_is_an_edge_and_survives_no_restart() {
        let s = Runtime::from_values(|name| (name == "LARP_GYRO_MODE").then(|| "aiming".into()));
        assert!(s.enabled_at_boot);
        s.calibrate();
        s.calibrate();
        assert_eq!(s.snapshot().calibration_request, 2);
        assert!(s.set(SettingId::GyroMode, 0));
        s.calibrate();
        assert_eq!(s.snapshot().calibration_request, 2);
        assert!(!s.set(SettingId::GyroSpace, 6));
        assert_eq!(s.snapshot().space, 0);
        assert_eq!(choice_index(SettingId::GyroTightening, "NaN"), None);
        assert_eq!(choice_index(SettingId::GyroTouchPause, "true"), Some(1));
    }
}
