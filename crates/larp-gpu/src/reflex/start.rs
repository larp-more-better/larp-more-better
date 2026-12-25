use std::collections::VecDeque;
use std::time::{Duration, Instant};

const PATHS: usize = 32;
const PATHS_NEEDED: usize = PATHS / 2;
const PERIODS: usize = 8;
const REMEMBERED: usize = 8;
const LATER_STEP: Duration = Duration::from_micros(500);
const EARLIER_STEP: Duration = Duration::from_millis(2);
const LONGEST_WAIT: Duration = Duration::from_millis(40);
const BREAK: Duration = Duration::from_millis(250);
const LEAST_HOLD: Duration = Duration::from_millis(5);
const DEFAULT_MARGIN: Duration = Duration::from_millis(8);
const MARGIN_MS: std::ops::RangeInclusive<f64> = 1.0..=60.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Rule {
    Off,
    Measure,
    Hold(Duration),
}

impl Rule {
    pub(super) fn parse(value: Option<&str>) -> Self {
        let Some(value) = value else { return Self::Off };
        let value = value.trim().to_ascii_lowercase();
        match value.as_str() {
            "on" | "true" | "auto" => return Self::Hold(DEFAULT_MARGIN),
            "measure" => return Self::Measure,
            _ => {}
        }
        match value.parse::<f64>() {
            Ok(ms) if MARGIN_MS.contains(&ms) => Self::Hold(Duration::from_secs_f64(ms / 1e3)),
            _ => Self::Off,
        }
    }

    pub(super) fn follows(self) -> bool {
        self != Self::Off
    }
}

#[derive(Default)]
struct Seen {
    ticks: u32,
    waits: u32,
    waited: Duration,
    longest_wait: Duration,
    leads: Duration,
    paths: Vec<Duration>,
    holds: Vec<Duration>,
}

#[derive(Default)]
pub(super) struct StartPace {
    begun: VecDeque<(u64, Instant)>,
    calling: Option<(u64, Instant)>,
    returned: Option<Instant>,
    paths: VecDeque<Duration>,
    periods: VecDeque<Duration>,
    holds: VecDeque<Duration>,
    lead: Option<Duration>,
    seen: Seen,
}

fn keep<T>(queue: &mut VecDeque<T>, value: T, most: usize) {
    if queue.len() == most {
        queue.pop_front();
    }
    queue.push_back(value);
}

fn millis(time: Duration) -> f64 {
    time.as_secs_f64() * 1e3
}

fn at_share(times: &mut [Duration], share: f64) -> Duration {
    times.sort_unstable();
    let last = times.len().saturating_sub(1);
    times.get((last as f64 * share).round() as usize).copied().unwrap_or_default()
}

fn ranked(times: &VecDeque<Duration>, needed: usize, rank: impl FnOnce(usize) -> usize) -> Option<Duration> {
    if times.len() < needed {
        return None;
    }
    let mut sorted: Vec<Duration> = times.iter().copied().collect();
    sorted.sort_unstable();
    sorted.get(rank(sorted.len())).copied()
}

impl StartPace {
    fn period(&self) -> Option<Duration> {
        ranked(&self.periods, PERIODS, |_| 1)
    }

    fn path(&self) -> Option<Duration> {
        ranked(&self.paths, PATHS_NEEDED, |n| n - 2)
    }

    fn hold(&self) -> Option<Duration> {
        ranked(&self.holds, PERIODS, |n| n / 2)
    }

    fn forget(&mut self) {
        self.paths.clear();
        self.periods.clear();
        self.holds.clear();
        self.lead = None;
    }

    pub(super) fn sees_presents(&self, now: Instant) -> bool {
        self.returned.is_some_and(|at| now.saturating_duration_since(at) <= BREAK)
    }

    pub(super) fn deadline(&mut self, now: Instant, ahead: u32, margin: Duration) -> Option<Instant> {
        let (Some(period), Some(path), Some(hold), Some(returned)) = (self.period(), self.path(), self.hold(), self.returned)
        else {
            self.lead = None;
            return None;
        };
        if !self.sees_presents(now) || hold < LEAST_HOLD {
            self.lead = None;
            return None;
        }
        let taken = returned + period * ahead;
        let natural = taken.saturating_duration_since(now);
        let wanted = path + margin;
        let before = self.lead.unwrap_or(natural);
        let stepped = if before > wanted {
            wanted.max(before.saturating_sub(LATER_STEP))
        } else {
            wanted.min(before + EARLIER_STEP)
        };
        let lead = stepped.min(natural.max(wanted));
        self.lead = Some(lead);
        let wait = natural.saturating_sub(lead).min(period).min(LONGEST_WAIT);
        (!wait.is_zero()).then(|| now + wait)
    }

    pub(super) fn begun(&mut self, frame: u64, at: Instant, waited: Duration) {
        keep(&mut self.begun, (frame, at), REMEMBERED);
        self.seen.ticks += 1;
        if !waited.is_zero() {
            self.seen.waits += 1;
            self.seen.waited += waited;
            self.seen.longest_wait = self.seen.longest_wait.max(waited);
        }
        self.seen.leads += self.lead.unwrap_or_default();
    }

    pub(super) fn posted(&mut self, frame: u64, at: Instant) {
        while let Some(&(number, began)) = self.begun.front()
            && number <= frame
        {
            self.begun.pop_front();
            if number == frame {
                let path = at.saturating_duration_since(began);
                keep(&mut self.paths, path, PATHS);
                self.seen.paths.push(path);
            }
        }
    }

    pub(super) fn calling(&mut self, frame: u64, at: Instant) {
        self.calling = Some((frame, at));
    }

    pub(super) fn returned(&mut self, frame: u64, at: Instant) {
        let Some((_, called)) = self.calling.take().filter(|(number, _)| *number == frame) else { return };
        let hold = at.saturating_duration_since(called);
        self.seen.holds.push(hold);
        if let Some(before) = self.returned.replace(at) {
            let period = at.saturating_duration_since(before);
            if period > BREAK {
                self.forget();
                return;
            }
            keep(&mut self.periods, period, PERIODS);
        }
        keep(&mut self.holds, hold, PERIODS);
    }

    pub(super) fn take_text(&mut self) -> Option<String> {
        let mut seen = std::mem::take(&mut self.seen);
        if seen.ticks == 0 || seen.paths.is_empty() || seen.holds.is_empty() {
            return None;
        }
        let ticks = f64::from(seen.ticks);
        Some(format!(
            "{} of {} ticks waited, {:.1} ms on average, the longest {:.1} ms; from a tick's start to its frame posted {:.1} ms \
             at the median and {:.1} at the 95th percentile; inside Present {:.1} ms at the median, {:.1} at the 5th \
             percentile; a frame each {:.1} ms; lead {:.1} ms",
            seen.waits,
            seen.ticks,
            millis(seen.waited) / ticks,
            millis(seen.longest_wait),
            millis(at_share(&mut seen.paths, 0.5)),
            millis(at_share(&mut seen.paths, 0.95)),
            millis(at_share(&mut seen.holds, 0.5)),
            millis(at_share(&mut seen.holds, 0.05)),
            self.period().map_or(0.0, millis),
            millis(seen.leads) / ticks,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, Copy)]
    struct Work {
        card: f64,
        simulation: f64,
        first_list: f64,
        recording: f64,
        submission: f64,
    }

    #[derive(Clone, Copy)]
    struct Shown {
        began: f64,
        posted: f64,
        called: f64,
        returned: f64,
        drawn: f64,
    }

    const PRESENT_COST: f64 = 0.2;
    const RETURNED_BEFORE_DRAWN: f64 = 2.3;
    const MARGIN: f64 = 7.0;

    fn play(margin: Option<f64>, frames: usize, mut work: impl FnMut(usize) -> Work) -> Vec<Shown> {
        let start = Instant::now();
        let at = |ms: f64| start + Duration::from_secs_f64(ms / 1e3);
        let since = |instant: Instant| instant.duration_since(start).as_secs_f64() * 1e3;
        let mut pace = StartPace::default();
        let mut shown: Vec<Shown> = Vec::new();
        let (mut told_posts, mut told_presents) = (0, 0);
        let (mut tick_free, mut render_free) = (0.0_f64, 0.0_f64);
        for frame in 0..frames {
            let Work { card, simulation, first_list, recording, submission } = work(frame);
            let mut began = tick_free;
            if let Some(margin) = margin {
                while let Some(past) = shown.get(told_posts).filter(|past| past.posted <= began) {
                    pace.posted(told_posts as u64 + 1, at(past.posted));
                    told_posts += 1;
                }
                while let Some(past) = shown.get(told_presents).filter(|past| past.returned <= began) {
                    pace.calling(told_presents as u64 + 1, at(past.called));
                    pace.returned(told_presents as u64 + 1, at(past.returned));
                    told_presents += 1;
                }
                let ahead = (frame - told_presents) as u32;
                let margin = Duration::from_secs_f64(margin / 1e3);
                if let Some(deadline) = pace.deadline(at(began), ahead, margin) {
                    began = since(deadline);
                }
                pace.begun(frame as u64 + 1, at(began), Duration::ZERO);
            }
            let last = shown.last().copied();
            let last_returned = last.map_or(0.0, |s| s.returned);
            let last_drawn = last.map_or(0.0, |s| s.drawn);
            let posted = (began + simulation).max(render_free);
            tick_free = posted + 3.0;
            render_free = (posted + recording).max(last_returned);
            let submitting = posted.max(last_returned);
            let first_work = (posted + first_list).max(submitting + 0.3);
            let called = (submitting + submission).max(posted + recording + 1.0);
            let drawn = (last_drawn.max(first_work) + card).max(called + 1.0);
            let returned = (called + PRESENT_COST).max(drawn - RETURNED_BEFORE_DRAWN);
            shown.push(Shown { began, posted, called, returned, drawn });
        }
        shown
    }

    fn rate(shown: &[Shown]) -> f64 {
        let (first, last) = (shown[0], shown[shown.len() - 1]);
        (shown.len() - 1) as f64 * 1e3 / (last.drawn - first.drawn)
    }

    fn delay(shown: &[Shown]) -> f64 {
        shown.iter().map(|s| s.drawn - s.began).sum::<f64>() / shown.len() as f64
    }

    fn wobble(frame: usize, width: f64) -> f64 {
        let turned = (frame as u32).wrapping_mul(2_654_435_761) >> 16;
        (f64::from(turned) / 65_535.0 - 0.5) * width
    }

    fn city(frame: usize) -> Work {
        Work {
            card: 26.1 + wobble(frame, 0.4),
            simulation: 11.0 + wobble(frame + 7, 2.0),
            first_list: 5.0 + wobble(frame + 3, 1.0),
            recording: 11.0 + wobble(frame + 13, 2.0),
            submission: 6.0,
        }
    }

    #[test]
    fn a_card_bound_frame_starts_later_without_losing_frames() {
        let (plain, paced) = (play(None, 1_200, city), play(Some(MARGIN), 1_200, city));
        let (plain, paced) = (&plain[600..], &paced[600..]);
        assert!((delay(plain) - 77.5).abs() < 3.0, "{}", delay(plain));
        assert!((rate(plain) - rate(paced)).abs() < 0.05, "{} {}", rate(plain), rate(paced));
        assert!(delay(paced) < delay(plain) - 22.0, "{} {}", delay(plain), delay(paced));
    }

    #[test]
    fn the_start_moves_a_little_each_frame() {
        let shown = play(Some(MARGIN), 1_200, city);
        let steps: Vec<f64> = shown.windows(2).map(|pair| pair[1].began - pair[0].began).collect();
        assert!(steps[200..].iter().all(|step| (23.0..29.0).contains(step)), "{steps:?}");
    }

    #[test]
    fn a_present_that_returns_almost_at_once_leaves_the_start_alone() {
        const PERIOD: Duration = Duration::from_millis(30);
        const FRAMES: u32 = 40;
        let is_held_back = |inside_present: Duration| {
            let start = Instant::now();
            let called_at = |frame: u32| start + PERIOD * frame + Duration::from_millis(20);
            let mut pace = StartPace::default();
            for frame in 1..=FRAMES {
                let (number, began) = (u64::from(frame), start + PERIOD * frame);
                pace.begun(number, began, Duration::ZERO);
                pace.posted(number, began + Duration::from_millis(10));
                pace.calling(number, called_at(frame));
                pace.returned(number, called_at(frame) + inside_present);
            }
            pace.deadline(called_at(FRAMES) + inside_present, 2, DEFAULT_MARGIN).is_some()
        };
        assert!(is_held_back(LEAST_HOLD));
        assert!(!is_held_back(LEAST_HOLD - Duration::from_micros(100)));
    }

    #[test]
    fn a_processor_bound_frame_never_waits() {
        let work = |frame: usize| Work {
            card: 12.0,
            simulation: 18.0 + wobble(frame, 2.0),
            first_list: 5.0,
            recording: 17.0 + wobble(frame + 5, 2.0),
            submission: 6.0,
        };
        let (plain, paced) = (play(None, 900, work), play(Some(MARGIN), 900, work));
        assert!(plain.iter().zip(&paced).all(|(plain, paced)| (plain.began - paced.began).abs() < 0.01));
    }

    #[test]
    fn a_frame_bound_by_its_recording_never_waits() {
        let work = |frame: usize| Work {
            card: 12.0,
            simulation: 9.0 + wobble(frame, 2.0),
            first_list: 5.0,
            recording: 22.0 + wobble(frame + 5, 2.0),
            submission: 6.0,
        };
        let (plain, paced) = (play(None, 900, work), play(Some(1.0), 900, work));
        assert!(plain.iter().zip(&paced).all(|(plain, paced)| (plain.began - paced.began).abs() < 0.01));
    }

    #[test]
    fn a_lighter_scene_gets_its_rate_back() {
        let work = |frame: usize| Work { card: if frame < 600 { 32.0 } else { 22.0 }, ..city(frame) };
        let (plain, paced) = (play(None, 900, work), play(Some(MARGIN), 900, work));
        assert!((rate(&plain[640..]) - rate(&paced[640..])).abs() < 0.1, "{} {}", rate(&plain[640..]), rate(&paced[640..]));
    }

    #[test]
    fn a_long_break_starts_over() {
        let start = Instant::now();
        let mut pace = StartPace::default();
        let mut at = start;
        for frame in 1..=40 {
            pace.begun(frame, at, Duration::ZERO);
            pace.posted(frame, at + Duration::from_millis(12));
            pace.calling(frame, at + Duration::from_millis(60));
            pace.returned(frame, at + Duration::from_millis(80));
            at += Duration::from_millis(26);
        }
        let now = at + Duration::from_millis(54);
        assert_eq!(pace.deadline(now, 3, Duration::from_millis(7)), Some(now + LATER_STEP));
        assert!(pace.lead.is_some());
        assert_eq!(pace.deadline(now + Duration::from_secs(1), 3, Duration::from_millis(7)), None);
        assert!(pace.lead.is_none());
        pace.calling(41, now + Duration::from_secs(1));
        pace.returned(41, now + Duration::from_secs(1));
        assert!(pace.paths.is_empty() && pace.periods.is_empty() && pace.holds.is_empty());
    }

    #[test]
    fn presents_are_seen_until_a_break_after_the_last() {
        let now = Instant::now();
        let mut pace = StartPace::default();
        assert!(!pace.sees_presents(now));
        pace.calling(1, now);
        assert!(!pace.sees_presents(now));
        pace.returned(1, now);
        assert!(pace.sees_presents(now + BREAK));
        assert!(!pace.sees_presents(now + BREAK + Duration::from_millis(1)));
    }

    #[test]
    fn a_tick_without_a_frame_and_a_frame_without_a_tick_leave_no_path() {
        let start = Instant::now();
        let mut pace = StartPace::default();
        pace.begun(1, start, Duration::ZERO);
        pace.begun(2, start + Duration::from_millis(5), Duration::ZERO);
        pace.posted(2, start + Duration::from_millis(30));
        assert_eq!(pace.paths, [Duration::from_millis(25)]);
        assert!(pace.begun.is_empty());
        pace.posted(3, start + Duration::from_millis(50));
        assert_eq!(pace.paths.len(), 1);
    }

    #[test]
    fn the_rule_reads_a_margin_in_milliseconds() {
        assert_eq!(Rule::parse(None), Rule::Off);
        for value in ["", "0", "off", "-3", "61", "nan", "later"] {
            assert_eq!(Rule::parse(Some(value)), Rule::Off, "{value}");
        }
        for value in ["on", " TRUE ", "auto"] {
            assert_eq!(Rule::parse(Some(value)), Rule::Hold(DEFAULT_MARGIN), "{value}");
        }
        assert_eq!(Rule::parse(Some("measure")), Rule::Measure);
        assert_eq!(Rule::parse(Some("4.5")), Rule::Hold(Duration::from_micros(4_500)));
        assert!(Rule::Measure.follows() && !Rule::Off.follows());
    }
}
