// SPDX-License-Identifier: GPL-3.0-or-later
//! Cobalt room_light::watch for the global lamp day/night mix. Observe only.
//! A reread describes title storage, never the contents of the immutable GPU copy.
use crate::{bufobj, flicker, frame, heapfeed, host, pieces, queue, regions, shadow, wcdemand};
use std::sync::{
    Mutex,
    atomic::{AtomicU64, Ordering::Relaxed},
};

const NIGHT: usize = 1576;

pub(super) fn value(data: &[u8]) -> Option<f32> {
    Some(f32::from_le_bytes(
        data.get(NIGHT..NIGHT + 4)?.try_into().ok()?,
    ))
}

fn changed(before: f32, now: f32) -> bool {
    !before.is_finite() || !now.is_finite() || (now - before).abs() > 0.02
}

#[derive(Clone, Copy)]
struct Sample {
    frame: u64,
    list: u64,
    address: u64,
    bytes: u32,
    night: f32,
}

enum Event {
    First(Option<Sample>),
    Split(Sample),
}

// Only the first successful binding represents each title frame and viewport.
// Report disagreements within it separately, without replacing the first.
#[derive(Default)]
struct History(Vec<([u32; 2], Sample)>);

impl History {
    fn observe(&mut self, size: [u32; 2], now: Sample) -> Option<Event> {
        if let Some((_, first)) = self.0.iter_mut().find(|(s, _)| *s == size) {
            if now.frame <= first.frame {
                return (now.frame == first.frame && changed(first.night, now.night))
                    .then_some(Event::Split(*first));
            }
            let old = std::mem::replace(first, now);
            return Some(Event::First((now.frame - old.frame == 1).then_some(old)));
        }
        if self.0.len() == 16 {
            self.0.remove(0);
        }
        self.0.push((size, now));
        Some(Event::First(None))
    }
}

// For rotating addresses only use permanent, coherent title memory. No
// cached pointer, temporary upload, fed/GPU backing, or demand-committed page.
// The engine can reuse storage. This measures the address, not object identity.
fn reread(old: Sample) -> Option<f32> {
    let at = usize::try_from(old.address).ok()?;
    let len = old.bytes as usize;
    let end = at.checked_add(len)?;
    if len < NIGHT + 4 || shadow::in_null_page(old.address) {
        return None;
    }
    let eligible = || {
        regions::descriptor_bytes_committed(at, len)
            && !regions::meets_guarded(at, len)
            && !wcdemand::overlaps_sparse(at, len)
            && !regions::touches_owned(at, len)
            && !regions::touches_taken(at, len)
            && !heapfeed::holds(old.address, 1)
            && !heapfeed::holds((end - 1) as u64, 1)
            && !pieces::holds(old.address, u64::from(old.bytes))
            && !heapfeed::p3::overlaps_gpu_write(at, end)
            && !host::flights_write(at, end)
            && bufobj::holding(at + NIGHT).is_none()
    };
    let mut word = [0; 4];
    (eligible() && heapfeed::p3::read_checked(at + NIGHT, &mut word) && eligible())
        .then(|| f32::from_le_bytes(word))
}

fn later(old: Sample, now: Sample, read: impl FnOnce(Sample) -> Option<f32>) -> Option<f32> {
    if old.address == now.address {
        // Already checked and read by the current snapshot.
        Some(now.night)
    } else {
        read(old)
    }
}

fn report(count: &AtomicU64) -> Option<u64> {
    let n = count.fetch_add(1, Relaxed) + 1;
    (n <= 20 || n.is_power_of_two()).then_some(n)
}

pub(super) fn bound(
    list: &host::HostList,
    viewport: [u32; 2],
    address: u64,
    bytes: u32,
    night: f32,
) {
    if !flicker::enabled() {
        return;
    }
    static HISTORY: Mutex<History> = Mutex::new(History(Vec::new()));
    static REWRITES: AtomicU64 = AtomicU64::new(0);
    static SPLITS: AtomicU64 = AtomicU64::new(0);
    let id = list.id();
    let title_frame = frame::current();
    let now = Sample {
        frame: title_frame,
        list: id,
        address,
        bytes,
        night,
    };
    let event = HISTORY
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .observe(viewport, now);
    let Some(event) = event else { return };
    let recorded_qpc = host::mini_pix_qpc();
    match event {
        Event::First(previous) => {
            let late = previous.and_then(|old| later(old, now, reread));
            let rewritten = previous
                .zip(late)
                .is_some_and(|(old, v)| changed(old.night, v));
            tracing::info!(title_frame, list = id, recorded_qpc, ?viewport, address, bytes,
                night_engine = night, previous_frame = ?previous.map(|s| s.frame),
                previous_list = ?previous.map(|s| s.list), previous_address = ?previous.map(|s| s.address),
                previous_night = ?previous.map(|s| s.night), night_a_frame_later = ?late,
                rewritten, "glow monitor: entry 55 night sample");
            if rewritten
                && let Some(count) = report(&REWRITES)
                && let (Some(old), Some(after)) = (previous, late)
            {
                tracing::info!(
                    count,
                    ?viewport,
                    title_frame = old.frame,
                    list = old.list,
                    address = old.address,
                    night_engine = old.night,
                    night_a_frame_later = after,
                    same_address = (address == old.address),
                    "glow monitor: entry 55 source changed"
                );
            }
        }
        Event::Split(first) => {
            let Some(count) = report(&SPLITS) else { return };
            tracing::info!(
                count,
                title_frame,
                list = id,
                recorded_qpc,
                ?viewport,
                address,
                night_engine = night,
                first_list = first.list,
                first_address = first.address,
                first_night = first.night,
                "glow monitor: entry 55 split"
            );
        }
    }
    // The presentation estimate is a hint. Match list, queue and fence
    // to the frame graph to identify the actual submission.
    list.after_signal(move |f| {
        let submission_present = queue::presented().saturating_add(1);
        let submitted_qpc = host::mini_pix_qpc();
        tracing::info!(
            title_frame,
            list = id,
            ?viewport,
            recorded_qpc,
            submission_present,
            submitted_qpc,
            queue = f.queue,
            fence = f.value,
            "glow monitor: entry 55 submitted"
        );
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(frame: u64, address: u64, night: f32) -> Sample {
        Sample {
            frame,
            list: frame + 5,
            address,
            bytes: 2048,
            night,
        }
    }

    #[test]
    fn exact_night_word_no_padding_or_clamp() {
        let mut data = [0xffu8; 2048];
        data[1576..1580].copy_from_slice(&[0x00, 0x00, 0x40, 0x3f]);
        assert_eq!(value(&data[..1579]), None);
        assert_eq!(value(&data[..1580]), Some(0.75));
        assert_eq!(value(&data), Some(0.75));
        data[1576..1580].copy_from_slice(&f32::NAN.to_le_bytes());
        assert!(value(&data).unwrap().is_nan());
    }

    #[test]
    fn threshold_and_nonfinite() {
        assert!(!changed(0., 0.02));
        assert!(changed(0.021, 0.));
        assert!(changed(0., f32::NAN));
        assert!(changed(f32::INFINITY, 0.));
    }

    #[test]
    fn previous_storage_is_distinct_from_current_engine_value() {
        let old = sample(10, 100, 0.25);
        let now = sample(11, 200, 0.5);
        assert_eq!(
            later(old, now, |s| {
                assert_eq!(s.address, 100);
                Some(0.75)
            }),
            Some(0.75)
        );
        assert_eq!(later(old, now, |_| None), None);
        assert_eq!(
            later(
                old,
                Sample {
                    address: 100,
                    ..now
                },
                |_| panic!()
            ),
            Some(0.5)
        );
    }

    #[test]
    fn first_per_viewport_and_only_consecutive_frames() {
        let mut h = History::default();
        let size = [3840, 2160];
        let first = sample(0, 100, 0.75);
        assert!(matches!(h.observe(size, first), Some(Event::First(None))));
        assert!(h.observe(size, first).is_none());
        assert!(matches!(
            h.observe(size, sample(0, 200, 0.25)),
            Some(Event::Split(_))
        ));
        assert!(matches!(
            h.observe([5120, 2880], first),
            Some(Event::First(None))
        ));
        assert!(matches!(h.observe(size, sample(1, 200, 0.25)),
            Some(Event::First(Some(old))) if old.address == 100 && old.night == 0.75));
        assert!(h.observe(size, first).is_none());
        assert!(matches!(
            h.observe(size, sample(3, 300, 0.25)),
            Some(Event::First(None))
        ));
        for x in 0..20 {
            h.observe([x, 1], first);
        }
        assert_eq!(h.0.len(), 16);
    }
}
