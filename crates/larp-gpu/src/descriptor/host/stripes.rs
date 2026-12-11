//! LARP_DESCRIPTOR_STRIPES selects the mapping once per heap. The default keeps the
//! original 64 low-bit locks. Modes 1 and 2 hash the slot into at most 1024 and
//! 16384 cache-line-sized locks respectively (64 KiB and 1 MiB per large heap).

// Adapted from Darner 710852a (descriptor/host.rs), based on ReVIctory
// 74ff043. The mapping is fixed for each heap's entire lifetime. Every
// reader, writer, eviction check and try-lock must choose the same stripe.
pub(super) struct Stripes {
    bits: u32,
    hash: bool,
}
impl Stripes {
    pub(super) fn new(count: usize, mode: u8) -> Self {
        let cap = match mode {
            1 => 10,
            2 => 14,
            _ => 6,
        };
        let bits = count
            .min(1 << cap)
            .next_power_of_two()
            .trailing_zeros()
            .clamp(6, cap);
        Self {
            bits,
            hash: cap != 6,
        }
    }
    pub(super) fn len(&self) -> usize {
        1usize << self.bits
    }
    #[inline]
    pub(super) fn at(&self, index: u32) -> usize {
        if self.hash {
            (index.wrapping_mul(0x9e37_79b1) >> (32 - self.bits)) as usize
        } else {
            index as usize & 63
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn descriptor_stripes_are_bounded_and_spread_regular_strides() {
        for size in [0, 1, 63, 128, 4096, 1000000, u32::MAX as usize] {
            for mode in [0, 1, 2] {
                let map = Stripes::new(size, mode);
                assert!((64..=16384).contains(&map.len()));
                for i in 0..10000 {
                    assert!(map.at(i) < map.len());
                }
                if mode == 0 {
                    assert_eq!(map.at(128), 0);
                }
            }
        }
        let m = Stripes::new(1 << 20, 2);
        assert!(
            (0..256)
                .map(|i| m.at(i * 64))
                .collect::<std::collections::HashSet<_>>()
                .len()
                > 200
        );
    }

    #[test]
    fn default_and_unknown_modes_keep_the_original_mapping() {
        for mode in [0, 3, 255] {
            let m = Stripes::new(1_000_000, mode);
            assert_eq!(m.len(), 64);
            for i in [0, 1, 63, 64, 999_999, u32::MAX] {
                assert_eq!(m.at(i), i as usize & 63);
            }
        }
        assert_eq!(Stripes::new(1_000_000, 1).len(), 1024);
        assert_eq!(Stripes::new(1_000_000, 2).len(), 16384);
    }

    fn xorshift(x: &mut u64) -> u64 {
        *x ^= *x << 13;
        *x ^= *x >> 7;
        *x ^= *x << 17;
        *x
    }

    fn contention(mode: u8, pattern: &str, threads: usize) -> (f64, u64) {
        use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
        const SLOTS: usize = 1 << 20;
        const BATCH: usize = 64;
        const BATCHES: usize = 4_000;
        let stripes = Stripes::new(SLOTS, mode);
        let locks: Vec<super::super::MadeStripe> =
            (0..stripes.len()).map(|_| super::super::MadeStripe::new(std::sync::Mutex::new(()))).collect();
        let made: Vec<AtomicU64> = (0..SLOTS).map(|_| AtomicU64::new(0)).collect();
        let views: Vec<[AtomicU64; 4]> = (0..SLOTS).map(|_| [const { AtomicU64::new(0) }; 4]).collect();
        let begin = std::sync::Barrier::new(threads);
        let started = std::time::Instant::now();
        let mut samples: Vec<u64> = std::thread::scope(|scope| {
            let workers: Vec<_> = (0..threads)
                .map(|t| {
                    let (stripes, locks, made, views, begin) = (&stripes, &locks, &made, &views, &begin);
                    scope.spawn(move || {
                        let mut rng = 0x9e37_79b9_7f4a_7c15u64 ^ (t as u64 + 1).wrapping_mul(0xbf58_476d_1ce4_e5b9);
                        let mut lat = Vec::with_capacity(BATCHES);
                        let mut table = 0usize;
                        let mut left = 0usize;
                        begin.wait();
                        for _ in 0..BATCHES {
                            let at = std::time::Instant::now();
                            for _ in 0..BATCH {
                                let r = xorshift(&mut rng);
                                let index = match pattern {
                                    "uniform" => (r as usize) % SLOTS,
                                    "stride64" => ((r as usize) % (SLOTS / 64)) * 64,
                                    _ => {
                                        if left == 0 {
                                            table = (r as usize) % (SLOTS - 64);
                                            left = 8 + (r >> 40) as usize % 25;
                                        }
                                        left -= 1;
                                        table + left
                                    }
                                };
                                let key = 1 + (r >> 20) % 16;
                                let _made = locks[stripes.at(index as u32)].0.lock().unwrap_or_else(|e| e.into_inner());
                                if made[index].load(Relaxed) != key && (r >> 8) % 10 == 0 {
                                    for word in &views[index] {
                                        word.store(key, Relaxed);
                                    }
                                    made[index].store(key, Relaxed);
                                }
                            }
                            lat.push(at.elapsed().as_nanos() as u64);
                        }
                        lat
                    })
                })
                .collect();
            workers.into_iter().flat_map(|w| w.join().unwrap()).collect()
        });
        let secs = started.elapsed().as_secs_f64();
        samples.sort_unstable();
        ((threads * BATCHES * BATCH) as f64 / secs, samples[samples.len() * 99 / 100])
    }

    #[test]
    #[ignore]
    fn descriptor_stripe_contention_by_mode() {
        let modes: Vec<u8> = match std::env::var("LARP_DESCRIPTOR_STRIPES").ok().and_then(|v| v.parse().ok()) {
            Some(mode) => vec![mode],
            None => vec![0, 1, 2],
        };
        for pattern in ["tables", "uniform", "stride64"] {
            for threads in [8usize, 16] {
                for &mode in &modes {
                    let (ops, p99) = contention(mode, pattern, threads);
                    println!(
                        "STRIPES mode={mode} locks={} pattern={pattern} threads={threads} {:.2}Mops/s p99_batch64={p99}ns",
                        Stripes::new(1 << 20, mode).len(),
                        ops / 1e6
                    );
                }
            }
        }
    }
}
