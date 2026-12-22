use super::radio_sbc::Encoder;
use std::{
    collections::VecDeque,
    sync::Mutex,
    time::{Duration, Instant},
};
struct Feed {
    samples: [VecDeque<f32>; 2],
    fresh: Option<Instant>,
    reader: Option<Instant>,
    ready: bool,
}
static FEED: Mutex<Feed> = Mutex::new(Feed {
    samples: [const { VecDeque::new() }; 2],
    fresh: None,
    reader: None,
    ready: false,
});

// Copy one active mono mix block. The caller only suppresses the original
// output when the Bluetooth writer is responding and accepted this block.
pub(super) fn push(id: usize, frame: &[f32]) -> bool {
    let slot = match id {
        78 => 0,
        2000 => 1,
        _ => return false,
    };
    if slot != 0 && !frame.iter().any(|v| v.abs() > 0.0001) {
        return false;
    }
    let Ok(mut f) = FEED.try_lock() else {
        return false;
    };
    let now = Instant::now();
    if !f.ready
        || f.reader
            .is_none_or(|t| now.duration_since(t) > Duration::from_millis(75))
    {
        return false;
    }
    if f.fresh
        .is_none_or(|t| now.duration_since(t) > Duration::from_millis(110))
    {
        for q in &mut f.samples {
            q.clear();
        }
    }
    f.fresh = Some(now);
    let q = &mut f.samples[slot];
    if q.len() + frame.len() > 4608 {
        q.drain(..384);
    }
    q.extend(frame.iter().copied());
    true
}

pub(super) struct Radio {
    enc: Encoder,
    seq: u16,
    due: Instant,
    active: bool,
    probe: bool,
    pub failures: u32,
}
impl Drop for Radio {
    fn drop(&mut self) {
        super::haptics::bluetooth_ready(false);
        if let Ok(mut f) = FEED.lock() {
            f.ready = false;
            for q in &mut f.samples {
                q.clear();
            }
            f.reader = None;
            f.fresh = None;
        }
    }
}
impl Radio {
    pub fn new() -> Self {
        if let Ok(mut f) = FEED.lock() {
            f.ready = false;
            f.samples = std::array::from_fn(|_| VecDeque::with_capacity(4864));
            f.fresh = None;
        }
        Self {
            enc: Encoder::new(),
            seq: 0,
            due: Instant::now(),
            active: false,
            probe: true,
            failures: 0,
        }
    }
    pub fn completed(&mut self, ok: bool) {
        let now = Instant::now();
        if let Ok(mut f) = FEED.lock() {
            f.ready = ok;
            f.reader = Some(now);
            if !ok {
                for q in &mut f.samples {
                    q.clear();
                }
                f.fresh = None;
            }
        }
        self.probe = !ok;
        if ok {
            self.failures = 0;
        } else {
            self.failures = self.failures.saturating_add(1);
            self.active = false;
            self.due = now + Duration::from_millis(500);
        }
    }
    pub fn packet(&mut self, rgb: Option<[u8; 3]>) -> Option<[u8; 334]> {
        let now = Instant::now();
        let mut f = FEED.try_lock().ok()?;
        f.reader = Some(now);
        if now < self.due {
            return None;
        }
        if !self.probe
            && f.fresh
                .is_none_or(|t| now.duration_since(t) > Duration::from_millis(750))
        {
            self.active = false;
            for q in &mut f.samples {
                q.clear();
            }
            return None;
        }
        if !self.probe
            && !self.active
            && f.samples.iter().all(|q| q.len() < 1152)
            && f.fresh
                .is_some_and(|t| now.duration_since(t) < Duration::from_millis(15))
        {
            return None;
        }
        let mut raw = [0f32; 384];
        let flush = f
            .fresh
            .is_some_and(|t| now.duration_since(t) > Duration::from_millis(10));
        for (slot, q) in f.samples.iter_mut().enumerate() {
            let n = q.len().min(384);
            if n == 384 || flush || self.active {
                let gain = [1.0, 0.60][slot] * super::haptics::bluetooth_gain();
                for (x, y) in raw.iter_mut().zip(q.drain(..n)) {
                    let sample = y * gain;
                    *x += sample;
                }
            }
        }
        drop(f);
        static SENT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        if raw.iter().any(|x| x.abs() > 0.0001) && !SENT.swap(true, std::sync::atomic::Ordering::Relaxed) {
            tracing::info!("DS4 Bluetooth speaker: first non-silent mix");
        }
        if !self.active {
            self.seq = 0;
            self.enc.reset();
            self.active = !self.probe;
            self.due = now;
        }
        self.due += Duration::from_millis(8);
        if self.due + Duration::from_millis(12) < now {
            self.due = now + Duration::from_millis(8);
        }
        let mut pcm = [0i16; 256];
        for (i, x) in raw.chunks_exact(3).enumerate() {
            // The game mix can contain the controller channel and the radio
            // channel at the same time.  Keeping headroom here avoids hard
            // clipping in the SBC encoder, which Bluetooth receivers expose
            // as crackle on louder effects.
            let level = |v: f32| (v * 12000.).clamp(-12000., 12000.) as i16;
            pcm[2 * i] = level((2. * x[0] + x[1]) / 3.);
            pcm[2 * i + 1] = level((x[1] + 2. * x[2]) / 3.);
        }
        let mut b = [0u8; 334];
        b[..5].copy_from_slice(&[0x15, 0xc4, 0xa2, 0xf0, 4]);
        if let Some(color) = rgb {
            b[3] |= 2;
            b[8..11].copy_from_slice(&color);
        }
        b[21..26].copy_from_slice(&[0x38, 0x38, 0, 0x4c, 0x85]);
        b[78..80].copy_from_slice(&self.seq.to_le_bytes());
        b[80] = 2;
        self.seq = self.seq.wrapping_add(2);
        for (i, chunk) in pcm.chunks_exact(128).enumerate() {
            let x = chunk.try_into().ok()?;
            self.enc
                .encode(x, x, (&mut b[81 + 112 * i..193 + 112 * i]).try_into().ok()?);
        }
        let crc = super::playstation::crc32(&[&[0xa2], &b[..330]]);
        b[330..].copy_from_slice(&crc.to_le_bytes());
        Some(b)
    }
}

pub(super) fn ready() -> bool {
    FEED.try_lock().is_ok_and(|f| {
        f.ready
            && f.reader
                .is_some_and(|t| t.elapsed() < Duration::from_millis(75))
    })
}
