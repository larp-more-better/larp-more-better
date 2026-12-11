//! Optional Present-boundary sparse GPU timestamp reporting (`LARP_TIME_HASH`,
//! `LARP_TIME_PHASES`, `LARP_TIME_TOP`) and barrier statistics (`LARP_BARRIER_STATS`).

use std::collections::VecDeque;
use std::fmt::Write as _;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write as _};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use larp_core::opts::{self, Command, WindowOpts};

use crate::barriers;
use crate::host::Host;
use crate::pipeline::dual;
use crate::queues;
use crate::sparse_time;

const WINDOW: Duration = Duration::from_secs(20);
const CONTROL_LIMIT: u64 = 4096;
const GPU_TAIL_FRAMES: u64 = 12;
const FLIPS_LISTED: usize = 256;
static STATE: OnceLock<Mutex<Measure>> = OnceLock::new();

pub(crate) fn init() {
    let env_path = |key| {
        std::env::var_os(key)
            .filter(|path| !path.is_empty())
            .map(PathBuf::from)
    };
    let control = env_path(opts::LIVE_FILE_ENV);
    if control.is_none()
        && !sparse_time::enabled()
        && !barriers::stats_enabled()
        && !queues::async_mask_log_enabled()
    {
        return;
    }
    let mut log = env_path("LARP_LIVE_WINDOW_LOG").unwrap_or_else(|| {
        if let Some(path) = &control {
            path.with_file_name("live_windows.jsonl")
        } else {
            env_path("LARP_DATA_DIR")
                .unwrap_or_default()
                .join("live_windows.jsonl")
        }
    });
    if control.as_ref() == Some(&log) {
        log.as_mut_os_string().push(".results.jsonl");
        tracing::warn!(path = %log.display(), "LARP_LIVE_WINDOW_LOG equals the control file; using a separate log");
    }
    let _ = STATE.set(Mutex::new(Measure {
        control: control.map(|path| Control {
            path,
            seen: None,
            warned: false,
        }),
        log,
        last_id: 0,
        flips: Vec::new(),
        frame: 0,
        qpc: 0,
        capture: None,
        waiting: VecDeque::new(),
        write_warned: false,
    }));
}

pub(crate) fn presented(host: &Host, qpc: u64) {
    let Some(state) = STATE.get() else { return };
    state.lock().unwrap_or_else(|e| e.into_inner()).boundary(host, qpc);
}

fn qpc_frequency() -> u64 {
    static FREQUENCY: OnceLock<u64> = OnceLock::new();
    *FREQUENCY.get_or_init(|| {
        let mut frequency = 0;
        unsafe { windows_sys::Win32::System::Performance::QueryPerformanceFrequency(&mut frequency) };
        frequency as u64
    })
}

fn qpc_json(frequency: u64, window_start: u64, first: Option<u64>, last: u64) -> String {
    format!(
        ",\"qpc_freq\":{frequency},\"qpc_window_start\":{window_start},\"qpc_first\":{},\"qpc_last\":{last}",
        first.map_or_else(|| "null".to_owned(), |first| first.to_string())
    )
}

struct Control {
    path: PathBuf,
    seen: Option<(SystemTime, u64)>,
    warned: bool,
}

impl Control {
    fn changed(&mut self) -> Option<Command> {
        let metadata = match std::fs::metadata(&self.path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return None,
            Err(error) => {
                if !std::mem::replace(&mut self.warned, true) {
                    tracing::warn!(%error, path = %self.path.display(), "LARP_LIVE_OPT_FILE: stat failed");
                }
                return None;
            }
        };
        let Ok(modified) = metadata.modified() else {
            return None;
        };
        let stamp = (modified, metadata.len());
        if self.seen == Some(stamp) {
            return None;
        }
        self.seen = Some(stamp);
        self.warned = false;
        let parsed = (|| {
            if !metadata.is_file() || metadata.len() > CONTROL_LIMIT {
                return Err("expected an ordinary file of at most 4096 bytes".to_owned());
            }
            let mut body = String::new();
            File::open(&self.path)
                .and_then(|file| file.take(CONTROL_LIMIT + 1).read_to_string(&mut body))
                .map_err(|e| e.to_string())?;
            if body.len() as u64 > CONTROL_LIMIT {
                return Err("control file is longer than 4096 bytes".to_owned());
            }
            Command::parse(&body)
        })();
        match parsed {
            Ok(command) => Some(command),
            Err(error) => {
                tracing::warn!(%error, path = %self.path.display(), "LARP_LIVE_OPT_FILE: command rejected");
                None
            }
        }
    }
}

struct Capture {
    id: Option<u64>,
    dual: Option<(bool, dual::Counts)>,
    start: Instant,
    first_frame: u64,
    qpc_start: u64,
    qpc_first: Option<u64>,
    previous: Instant,
    presents_ms: Vec<f64>,
    psos: u64,
    unrecorded: u64,
    phase_overflow: u64,
    top_overflow: u64,
    timer: Option<sparse_time::Report>,
    barrier_start: barriers::BarrierStatsSnapshot,
    queue_start: ([u64; 2], [u64; 2]),
}

impl Capture {
    fn new(id: Option<u64>, now: Instant, frame: u64, qpc: u64, psos: u64) -> Self {
        let timed = sparse_time::enabled();
        Self {
            id,
            dual: dual::armed().then(|| (opts::pso_bank_b_published(), dual::counts())),
            start: now,
            first_frame: frame + 1,
            qpc_start: qpc,
            qpc_first: None,
            previous: now,
            psos,
            unrecorded: if timed { sparse_time::unrecorded() } else { 0 },
            phase_overflow: if timed { sparse_time::phase_overflow() } else { 0 },
            top_overflow: if timed { sparse_time::top_overflow() } else { 0 },
            presents_ms: Vec::new(),
            timer: timed.then(|| Arc::new(Mutex::default())),
            barrier_start: barriers::stats_snapshot(),
            queue_start: if queues::async_mask_log_enabled() {
                queues::release_counts_snapshot()
            } else {
                ([0; 2], [0; 2])
            },
        }
    }
}

struct Completed {
    capture: Capture,
    last_frame: u64,
    qpc_last: u64,
    stopped: Instant,
    opts: Option<WindowOpts>,
    dual_end: dual::Counts,
    psos: u64,
    unrecorded: u64,
    phase_overflow: u64,
    top_overflow: u64,
    barrier_end: barriers::BarrierStatsSnapshot,
    queue_end: ([u64; 2], [u64; 2]),
    full: bool,
}

impl Completed {
    fn line(mut self) -> String {
        let mut out = String::new();
        let elapsed = (self.stopped - self.capture.start).as_secs_f64();
        let frames = self.capture.presents_ms.len() as u64;
        let kind = if self.capture.id.is_some() {
            "live_window"
        } else {
            "gpu_timing"
        };
        let id = self
            .capture
            .id
            .map_or_else(|| "null".to_owned(), |id| id.to_string());
        let fps = if elapsed > 0.0 {
            frames as f64 / elapsed
        } else {
            0.0
        };
        let ms = &mut self.capture.presents_ms;
        ms.sort_unstable_by(f64::total_cmp);
        let tail = ms.len().div_ceil(100);
        let tail_ms = ms[ms.len() - tail..].iter().sum::<f64>();
        let low = if tail_ms > 0.0 {
            1_000.0 * tail as f64 / tail_ms
        } else {
            0.0
        };
        let p99 = ms
            .get((ms.len() * 99).div_ceil(100).saturating_sub(1))
            .copied()
            .unwrap_or(0.0);
        let _ = write!(
            out,
            "{{\"schema\":\"larp-live/1\",\"kind\":\"{kind}\",\"window_id\":{id},\"complete\":{},\"seconds\":{elapsed:.3},\"first_frame\":{},\"last_frame\":{},\"frames\":{frames},\"present_fps\":{fps:.3},\"present_one_percent_low_fps\":{low:.3},\"present_p99_ms\":{p99:.3},\"psos_made_in_window\":{},\"gpu_unrecorded_pairs\":{}",
            self.full, self.capture.first_frame, self.last_frame, self.psos, self.unrecorded
        );
        out.push_str(&qpc_json(qpc_frequency(), self.capture.qpc_start, self.capture.qpc_first, self.qpc_last));
        if let Some(opts) = &self.opts {
            let _ = write!(out, ",\"epoch\":{},\"opts_active\":{{", opts.epoch);
            for (i, entry) in opts.entries.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                // IDs come from the opts grammar or from compile-time switch IDs.
                let _ = write!(out, "\"{}\":{}", entry.id, entry.on);
            }
            out.push_str("},\"toggles_on_not_consulted\":[");
            for (i, entry) in opts
                .entries
                .iter()
                .filter(|e| e.on && !e.consulted)
                .enumerate()
            {
                if i > 0 {
                    out.push(',');
                }
                let _ = write!(out, "\"{}\"", entry.id);
            }
            out.push(']');
        }
        if let Some((bank_b, since)) = &self.capture.dual {
            let _ = write!(out, ",\"dual_pso\":{}", self.dual_end.window_json(since, *bank_b));
        }
        out.push_str(",\"gpu_timing\":");
        if let Some(report) = &self.capture.timer {
            let mut guard = report.lock().unwrap_or_else(|e| e.into_inner());
            guard.write(&mut out, frames);
            guard.write_extra(&mut out, frames, self.phase_overflow, self.top_overflow);
        } else {
            out.push_str("null");
        }
        if barriers::stats_enabled() {
            barriers::write_stats_json(&mut out, self.capture.barrier_start, self.barrier_end, frames);
        }
        if queues::async_mask_log_enabled() {
            let gfx_sub = self.queue_end.0[queues::GRAPHICS].saturating_sub(self.capture.queue_start.0[queues::GRAPHICS]);
            let cmp_sub = self.queue_end.0[queues::COMPUTE].saturating_sub(self.capture.queue_start.0[queues::COMPUTE]);
            let gfx_exe = self.queue_end.1[queues::GRAPHICS].saturating_sub(self.capture.queue_start.1[queues::GRAPHICS]);
            let cmp_exe = self.queue_end.1[queues::COMPUTE].saturating_sub(self.capture.queue_start.1[queues::COMPUTE]);
            let host_queues = queues::host_queue_count();
            let compute_q = queues::compute_queue_kind();
            let state = queues::async_mask_state();
            let async_on = state.and_then(|s| s.async_switch_on);
            let mask_str = state
                .and_then(|s| s.active_mask)
                .map_or_else(|| "null".to_owned(), |m| format!("\"{m:#06x}\""));
            let _ = write!(
                out,
                ",\"async_mask_log\":{{\"async_switch_on\":{},\"active_mask\":{mask_str},\"host_queues\":{host_queues},\"compute_queue_type\":\"{compute_q}\",\"graphics_submits\":{gfx_sub},\"compute_submits\":{cmp_sub},\"graphics_executes\":{gfx_exe},\"compute_executes\":{cmp_exe}}}",
                async_on.map_or_else(|| "null".to_owned(), |b| b.to_string()),
            );
            tracing::info!(
                frames,
                async_switch_on = ?async_on,
                active_mask = %mask_str,
                host_queues,
                compute_queue_type = compute_q,
                graphics_submits = gfx_sub,
                compute_submits = cmp_sub,
                graphics_executes = gfx_exe,
                compute_executes = cmp_exe,
                "LARP_ASYNC_MASK_LOG window"
            );
        }
        out.push_str("}\n");
        out
    }
}

fn flip(window_id: u64, first_frame: u64, bank: u8) -> String {
    format!("w{window_id}:f{first_frame}:b{bank}")
}

struct Measure {
    control: Option<Control>,
    log: PathBuf,
    last_id: u64,
    flips: Vec<String>,
    frame: u64,
    qpc: u64,
    capture: Option<Capture>,
    waiting: VecDeque<Completed>,
    write_warned: bool,
}

impl Measure {
    fn write_line(&mut self, line: String) {
        if let Some(parent) = self.log.parent().filter(|p| !p.as_os_str().is_empty()) {
            let _ = std::fs::create_dir_all(parent);
        }
        let wrote = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.log)
            .and_then(|mut file| file.write_all(line.as_bytes()));
        if let Err(error) = wrote {
            if !std::mem::replace(&mut self.write_warned, true) {
                tracing::warn!(%error, path = %self.log.display(), "live measurement report could not be appended");
            }
        } else {
            self.write_warned = false;
            tracing::info!(report = %line.trim_end(), "live measurement");
        }
    }

    fn bank_published(&mut self) {
        let bank = u8::from(opts::pso_bank_b_published());
        tracing::info!(
            window_id = self.last_id,
            presented_frame = self.frame,
            first_frame = self.frame + 1,
            bank,
            "dual_pso: bank published at Present, lists reset from here on latch it"
        );
        if self.flips.len() < FLIPS_LISTED {
            self.flips.push(flip(self.last_id, self.frame + 1, bank));
        }
        larp_core::bench::label("pso_bank", bank.to_string());
        larp_core::bench::label("pso_bank_flips", self.flips.join(" "));
    }

    fn boundary(&mut self, host: &Host, qpc: u64) {
        let now = Instant::now();
        self.frame += 1;
        self.qpc = qpc;
        let psos = crate::pipeline::host_counts()[0];
        let command = self
            .control
            .as_mut()
            .and_then(Control::changed)
            .filter(|command| {
                if command.window_id <= self.last_id {
                    tracing::warn!(
                        id = command.window_id,
                        last = self.last_id,
                        "LARP_LIVE_OPT_FILE: window_id must increase"
                    );
                    return false;
                }
                true
            });
        if let Some(capture) = &mut self.capture {
            capture
                .presents_ms
                .push((now - capture.previous).as_secs_f64() * 1_000.0);
            capture.previous = now;
            capture.qpc_first.get_or_insert(qpc);
        }
        let full = self
            .capture
            .as_ref()
            .is_some_and(|cap| now - cap.start >= WINDOW);
        let live = self.capture.as_ref().is_some_and(|cap| cap.id.is_some());
        let previous = self.capture.as_ref().and_then(|cap| cap.timer.as_ref());
        let opts = if sparse_time::enabled() || command.is_some() || (full && live) {
            host.measure_boundary(self.frame, previous, || {
                command
                    .as_ref()
                    .map(opts::apply)
                    .or_else(|| (full && live).then(opts::close_window))
            })
        } else {
            None
        };
        if (full || command.is_some())
            && let Some(capture) = self.capture.take()
        {
            self.waiting.push_back(Completed {
                opts: if capture.id.is_some() { opts } else { None },
                dual_end: dual::counts(),
                psos: psos.saturating_sub(capture.psos),
                unrecorded: if capture.timer.is_some() {
                    sparse_time::unrecorded().saturating_sub(capture.unrecorded)
                } else {
                    0
                },
                phase_overflow: if capture.timer.is_some() {
                    sparse_time::phase_overflow().saturating_sub(capture.phase_overflow)
                } else {
                    0
                },
                top_overflow: if capture.timer.is_some() {
                    sparse_time::top_overflow().saturating_sub(capture.top_overflow)
                } else {
                    0
                },
                barrier_end: barriers::stats_snapshot(),
                queue_end: if queues::async_mask_log_enabled() {
                    queues::release_counts_snapshot()
                } else {
                    ([0; 2], [0; 2])
                },
                capture,
                last_frame: self.frame,
                qpc_last: qpc,
                stopped: now,
                full,
            });
        }
        if let Some(command) = command {
            self.last_id = command.window_id;
            self.capture = Some(Capture::new(Some(command.window_id), now, self.frame, qpc, psos));
            tracing::info!(window_id = self.last_id, "live measurement window started");
            if dual::armed() {
                self.bank_published();
            }
        } else if self.capture.is_none()
            && (sparse_time::enabled() || barriers::stats_enabled() || queues::async_mask_log_enabled())
        {
            self.capture = Some(Capture::new(None, now, self.frame, qpc, psos));
        }
        while self.waiting.front().is_some_and(|cap| {
            self.frame - cap.last_frame >= GPU_TAIL_FRAMES
                || cap
                    .capture
                    .timer
                    .as_ref()
                    .is_none_or(|report| Arc::strong_count(report) == 1)
        }) {
            let line = self.waiting.pop_front().unwrap().line();
            self.write_line(line);
        }
    }

    fn flush_shutdown(&mut self) {
        if let Some(host) = crate::host::host_if_initialized()
            && sparse_time::enabled()
        {
            let previous = self.capture.as_ref().and_then(|cap| cap.timer.as_ref());
            host.measure_shutdown(self.frame, previous);
        }
        if let Some(capture) = self.capture.take()
            && !capture.presents_ms.is_empty()
        {
            let psos = crate::pipeline::host_counts()[0];
            self.waiting.push_back(Completed {
                opts: capture.id.is_some().then(opts::close_window),
                dual_end: dual::counts(),
                psos: psos.saturating_sub(capture.psos),
                unrecorded: if capture.timer.is_some() {
                    sparse_time::unrecorded().saturating_sub(capture.unrecorded)
                } else {
                    0
                },
                phase_overflow: if capture.timer.is_some() {
                    sparse_time::phase_overflow().saturating_sub(capture.phase_overflow)
                } else {
                    0
                },
                top_overflow: if capture.timer.is_some() {
                    sparse_time::top_overflow().saturating_sub(capture.top_overflow)
                } else {
                    0
                },
                barrier_end: barriers::stats_snapshot(),
                queue_end: if queues::async_mask_log_enabled() {
                    queues::release_counts_snapshot()
                } else {
                    ([0; 2], [0; 2])
                },
                capture,
                last_frame: self.frame,
                qpc_last: self.qpc,
                stopped: Instant::now(),
                full: false,
            });
        }
        while let Some(completed) = self.waiting.pop_front() {
            let line = completed.line();
            self.write_line(line);
        }
    }
}

pub(crate) fn finish() {
    if let Some(state) = STATE.get() {
        state.lock().unwrap_or_else(|e| e.into_inner()).flush_shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn control(name: &str) -> Control {
        let dir = std::env::temp_dir().join(format!("larp-measure-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        Control { path: dir.join("live.opts"), seen: None, warned: false }
    }

    fn done(control: Control) {
        std::fs::remove_dir_all(control.path.parent().unwrap()).unwrap();
    }

    #[test]
    fn a_control_file_is_one_command_for_each_change_of_it() {
        let mut control = control("changes");
        assert!(control.changed().is_none());
        std::fs::write(&control.path, "window_id=1\nopts=LARP-PSO-BANK=1\n").unwrap();
        let first = control.changed().unwrap();
        assert_eq!((first.window_id, first.pso_bank_b()), (1, Some(true)));
        for _ in 0..3 {
            assert!(control.changed().is_none());
        }
        std::fs::write(&control.path, "window_id=12\nopts=LARP-PSO-BANK=0\n").unwrap();
        let second = control.changed().unwrap();
        assert_eq!((second.window_id, second.pso_bank_b()), (12, Some(false)));
        assert!(control.changed().is_none());
        std::fs::write(&control.path, "window_id=123\nopts=\n").unwrap();
        let third = control.changed().unwrap();
        assert_eq!((third.window_id, third.pso_bank_b()), (123, None));
        done(control);
    }

    #[test]
    fn a_control_file_that_is_no_command_changes_nothing() {
        let mut control = control("rejected");
        let long = format!("window_id=4\nopts=LARP-PSO-BANK=1\n{}", " ".repeat(CONTROL_LIMIT as usize));
        for (n, bad) in [
            "opts=LARP-PSO-BANK=1\n",
            "window_id=0\nopts=LARP-PSO-BANK=1\n",
            "window_id=2\nopts=W5-T253-BYPASS=1\n",
            "window_id=3\nopts=LARP-PSO-BANK=1\nopts=LARP-PSO-BANK=0\n",
            long.as_str(),
        ]
        .into_iter()
        .enumerate()
        {
            std::fs::write(&control.path, format!("{bad}{}", "\n".repeat(n))).unwrap();
            assert!(control.changed().is_none(), "{bad:?}");
        }
        std::fs::write(&control.path, "window_id=5\nopts=LARP-PSO-BANK=1\n").unwrap();
        assert_eq!(control.changed().map(|command| command.window_id), Some(5));
        done(control);
    }

    #[test]
    fn a_window_line_carries_the_qpc_of_the_presents_of_its_first_and_last_frame() {
        let start = Instant::now();
        let mut capture = Capture::new(Some(3), start, 99, 5_000, 0);
        for (n, qpc) in [7_000, 9_000, 11_000].into_iter().enumerate() {
            capture.presents_ms.push(16.0 + n as f64);
            capture.qpc_first.get_or_insert(qpc);
        }
        let line = Completed {
            capture,
            last_frame: 102,
            qpc_last: 11_000,
            stopped: start + Duration::from_millis(51),
            opts: None,
            dual_end: dual::counts(),
            psos: 0,
            unrecorded: 0,
            phase_overflow: 0,
            top_overflow: 0,
            barrier_end: barriers::stats_snapshot(),
            queue_end: ([0; 2], [0; 2]),
            full: false,
        }
        .line();
        let frequency = qpc_frequency();
        assert!(frequency > 0);
        assert!(line.contains("\"first_frame\":100,\"last_frame\":102,\"frames\":3,"), "{line}");
        let qpc = format!(
            ",\"qpc_freq\":{frequency},\"qpc_window_start\":5000,\"qpc_first\":7000,\"qpc_last\":11000,"
        );
        assert!(line.contains(&qpc), "{line}");
    }

    #[test]
    fn a_window_with_no_present_has_no_first_qpc() {
        assert_eq!(
            qpc_json(10_000_000, 1, None, 2),
            ",\"qpc_freq\":10000000,\"qpc_window_start\":1,\"qpc_first\":null,\"qpc_last\":2"
        );
    }

    #[test]
    fn a_flip_is_listed_by_its_window_its_first_frame_and_its_bank() {
        assert_eq!(flip(7, 1201, 1), "w7:f1201:b1");
        assert_eq!(flip(8, 1500, 0), "w8:f1500:b0");
    }
}
