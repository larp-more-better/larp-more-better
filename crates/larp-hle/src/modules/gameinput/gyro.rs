//! Gyro belongs to one actual pad connection, never a keyboard or synthetic Xbox pad.
//! Only the title's camera tick decides whether motion may steer the camera. A new
//! gate or controller starts fresh; no motion from menus or braking is replayed.
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use super::{PadConnection, gyro_math::Tracker, lock};
use larp_ingame_ui::{GyroSettings, set_gyro_calibration_status as status};

pub(super) type Sample = (Instant, [f32; 3], [f32; 3], bool);
const MAX_GAP: Duration = Duration::from_millis(50);
const CAMERA_GAP: Duration = Duration::from_millis(100);
static SENSOR: AtomicBool = AtomicBool::new(false);
pub(super) fn sensor_wanted() -> bool {
    SENSOR.load(Ordering::Acquire)
}
pub(super) fn focus_lost() {
    if sensor_wanted() {
        lock(&STATE).clear();
    }
}
static STATE: LazyLock<Mutex<Motion>> = LazyLock::new(|| Mutex::new(Motion::default()));

#[derive(Default)]
struct Motion {
    tracker: Tracker,
    owner: Option<PadConnection>,
    last: Option<Instant>,
    config: Option<(u8, u8)>,
    gate: Option<Instant>,
    since: Option<Instant>,
    pending: [f32; 2],
    blend: Option<(usize, u32, [f32; 2])>,
    request: u32,
    calibration: Option<Calibration>,
    touch_held: bool,
}

#[derive(Default)]
struct Calibration {
    sum: [f64; 3],
    count: u32,
    start: Option<Instant>,
}

fn magnitude(v: [f32; 3]) -> f32 {
    v[0].hypot(v[1]).hypot(v[2])
}

impl Calibration {
    fn push(&mut self, at: Instant, w: [f32; 3], a: [f32; 3]) -> Result<Option<[f32; 3]>, ()> {
        if magnitude(w) > 0.075 || !(9.1..=10.5).contains(&magnitude(a)) {
            return Err(());
        }
        let start = *self.start.get_or_insert(at);
        for (s, v) in self.sum.iter_mut().zip(w) {
            *s += f64::from(v);
        }
        self.count += 1;
        Ok(
            (self.count >= 24 && at.saturating_duration_since(start) >= Duration::from_secs(1))
                .then(|| self.sum.map(|x| (x / f64::from(self.count)) as f32)),
        )
    }
}

impl Motion {
    fn clear(&mut self) {
        self.gate = None;
        self.since = None;
        self.pending = [0.0; 2];
        self.blend = None;
        self.tracker.reset_baseline();
    }
    fn camera(
        &mut self,
        at: Instant,
        mode: u8,
        allowed: bool,
        block: usize,
        tick: u32,
    ) -> [f32; 2] {
        let previous = self.gate;
        if !allowed
            || self.config.map(|c| c.0) != Some(mode)
            || self.owner.is_none()
            || self.touch_held
            || self.calibration.is_some()
            || self
                .last
                .is_none_or(|last| at.saturating_duration_since(last) > MAX_GAP)
        {
            self.clear();
            return [0.0; 2];
        }
        if previous.is_none_or(|last| at.saturating_duration_since(last) > CAMERA_GAP) {
            self.clear();
            self.since = Some(at);
        }
        self.gate = Some(at);
        if let Some((old_block, old_tick, delta)) = self.blend
            && old_block != block
            && old_tick == tick
            && tick != 0
        {
            return delta;
        }
        let delta = std::mem::take(&mut self.pending);
        self.blend = Some((block, tick, delta));
        delta
    }
    fn poll(
        &mut self,
        s: &GyroSettings,
        at: Instant,
        owner: Option<PadConnection>,
        sample: Option<Sample>,
        input: bool,
    ) {
        let cfg = (s.mode, s.space);
        if self.config != Some(cfg) {
            self.clear();
            self.config = Some(cfg);
        }
        if self.owner != owner {
            if self.calibration.take().is_some() {
                status(3);
            }
            self.clear();
            self.owner = owner;
            self.last = None;
            self.touch_held = false;
            self.tracker = Tracker::default();
        }
        if s.calibration_request != self.request {
            self.request = s.calibration_request;
            self.calibration = None;
            self.clear();
            if owner.is_none() {
                status(3);
            } else if s.mode == 0
                || sample.is_none_or(|x| at.saturating_duration_since(x.0) > MAX_GAP)
            {
                status(4);
            } else {
                self.calibration = Some(Calibration::default());
                status(1);
            }
        }
        let fresh = sample.filter(|(t, w, a, _)| {
            at.saturating_duration_since(*t) <= MAX_GAP && w.iter().chain(a).all(|n| n.is_finite())
        });
        let Some((t, w, a, touched)) = fresh else {
            if self.calibration.take().is_some() {
                status(4);
            }
            self.clear();
            self.last = None;
            return;
        };
        self.touch_held = s.touch_pause && touched;
        if !input || self.touch_held || self.calibration.is_some() {
            self.clear();
        }
        if self.last.is_some_and(|last| t <= last) {
            return;
        }
        let previous = self.last.replace(t);
        let dt = previous.map_or(0., |old| t.saturating_duration_since(old).as_secs_f32());
        if dt > MAX_GAP.as_secs_f32() {
            self.clear();
            if self.calibration.take().is_some() {
                status(4);
            }
        }
        if let Some(cal) = &mut self.calibration {
            match cal.push(t, w, a) {
                Ok(Some(mean)) => {
                    self.tracker.set_bias(mean);
                    self.calibration = None;
                    status(2);
                }
                Ok(None) => {}
                Err(()) => {
                    self.calibration = None;
                    status(5);
                }
            }
            return;
        }
        let gate = self
            .gate
            .is_some_and(|g| at.saturating_duration_since(g) <= CAMERA_GAP)
            && self
                .since
                .zip(previous)
                .is_some_and(|(opened, prior)| prior >= opened);
        let paused = !input || self.touch_held || !gate || s.mode == 0;
        let d = self
            .tracker
            .step(s.space, w, a, dt, s.deadzone, s.tighten, paused);
        if !paused {
            self.pending[0] += d[0] * s.sensitivity;
            self.pending[1] += d[1] * s.sensitivity_y;
        }
    }
}

pub(super) fn poll(
    s: &GyroSettings,
    owner: Option<PadConnection>,
    sample: Option<Sample>,
    may_input: bool,
) {
    let enabled = s.mode != 0 && larp_ingame_ui::gyro::enabled_at_boot();
    let was = SENSOR.swap(enabled, Ordering::AcqRel);
    if !enabled && !was {
        return;
    }
    lock(&STATE).poll(s, Instant::now(), owner, sample, may_input);
}

pub(crate) fn host_allows() -> bool {
    super::mouse::game_window_focused()
        && !super::script::host_input_isolated()
        && !larp_gpu::pipeline::holding_input()
        && !larp_gpu::overlay::ingame::is_open()
}
pub(crate) fn camera(mode: u8, allowed: bool, block: usize, tick: u32) -> [f32; 2] {
    lock(&STATE).camera(Instant::now(), mode, allowed, block, tick)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn new_gate_blend_touch_and_stall_never_replay_stale_motion() {
        let t = Instant::now();
        let mut state = Motion {
            config: Some((2, 0)),
            owner: Some(PadConnection::Hid(1)),
            last: Some(t),
            pending: [8., 9.],
            ..Default::default()
        };
        assert_eq!(state.camera(t, 2, true, 1, 1), [0.; 2]);
        state.pending = [0.2, 0.3];
        assert_eq!(state.camera(t, 2, true, 1, 2), [0.2, 0.3]);
        assert_eq!(state.camera(t, 2, true, 2, 2), [0.2, 0.3]);
        state.pending = [1., 1.];
        assert_eq!(state.camera(t, 2, false, 1, 3), [0.; 2]);
        assert_eq!(state.camera(t, 2, true, 1, 4), [0.; 2]);
        state.touch_held = true;
        state.pending = [8., 9.];
        assert_eq!(state.camera(t, 2, true, 2, 4), [0.; 2]);
        state.touch_held = false;
        state.pending = [6., 7.];
        assert_eq!(
            state.camera(t + Duration::from_secs(1), 2, true, 1, 5),
            [0.; 2]
        );
    }
    #[test]
    fn transitions_drop_old_samples_and_cancel_other_pads_calibration() {
        let t = Instant::now();
        let mut st = Motion::default();
        let mut s = GyroSettings {
            mode: 1,
            space: 2,
            sensitivity: 1.,
            sensitivity_y: 1.,
            deadzone: 0.,
            tighten: 0.,
            touch_pause: true,
            calibration_request: 0,
        };
        let a = Some(PadConnection::Hid(10));
        let b = Some(PadConnection::Sdl(11));
        let packet = |ms, held| {
            Some((
                t + Duration::from_millis(ms),
                [0., 0.9, 0.],
                [0., 9.80665, 0.],
                held,
            ))
        };
        for ms in [0, 8, 16] {
            st.poll(
                &s,
                t + Duration::from_millis(ms),
                a,
                packet(ms, false),
                true,
            );
        }
        assert_eq!(st.pending, [0.; 2]); // native camera hasn't taken ownership yet
        st.camera(t + Duration::from_millis(17), 1, true, 1, 1);
        for ms in [24, 32, 40, 48, 56] {
            st.poll(
                &s,
                t + Duration::from_millis(ms),
                a,
                packet(ms, false),
                true,
            );
        }
        assert!(st.pending[0].abs() > 0.0001);
        let tt = t + Duration::from_millis(64);
        st.poll(&s, tt, a, packet(64, true), true);
        assert_eq!(st.camera(tt, 1, true, 1, 2), [0.; 2]);
        s.calibration_request += 1;
        let zero = Some((
            tt + Duration::from_millis(8),
            [0.; 3],
            [0., 9.80665, 0.],
            false,
        ));
        st.poll(&s, tt + Duration::from_millis(8), a, zero, false); // F10 is open: calibration still runs
        assert!(st.calibration.is_some());
        st.poll(&s, tt + Duration::from_millis(8), b, zero, false);
        assert!(st.calibration.is_none());
        assert_eq!(st.pending, [0.; 2]);
        st.poll(&s, tt + Duration::from_secs(1), b, zero, true);
        assert!(st.last.is_none());
    }
    #[test]
    fn calibration_measures_stillness_and_rejects_active_motion() {
        let t = Instant::now();
        let mut c = Calibration::default();
        let g = [0., 9.80665, 0.];
        assert!(c.push(t, [1., 0., 0.], g).is_err());
        let mut result = None;
        for i in 0..=100 {
            result = c
                .push(t + Duration::from_millis(i * 10), [0.01, 0.02, 0.], g)
                .unwrap();
        }
        assert_eq!(result, Some([0.01, 0.02, 0.]));
    }
}
