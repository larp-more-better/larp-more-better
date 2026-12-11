//! Dedicated non-in-game CPU microbenchmark & contention suite.
//!
//! Run under Wine (`x86_64-pc-windows-msvc`, `--release`) via:
//! `wine cpu_bench_suite-*.exe --ignored --nocapture`
//!
//! Emits structured `CPU_BENCH_JSON: {...}` lines for offline host
//! contention profiling. Additional `#[test] #[ignore]` harnesses can be added
//! benchmarks using the same `emit_bench_json(...)` schema in any workspace crate!

use std::hint::black_box;
use std::sync::Barrier;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Instant;

use larp_core::CachePadded128;
use larp_core::opts::{Command, LiveCpuOpts, LiveToggle, Registry, Runtime};

#[repr(align(64))]
struct Align64<T>(T);

fn percentiles_us(samples_ns: &mut [u64]) -> (f64, f64) {
    if samples_ns.is_empty() {
        return (0.0, 0.0);
    }
    samples_ns.sort_unstable();
    let p50_idx = (samples_ns.len() - 1) / 2;
    let p99_idx = ((samples_ns.len() - 1) * 99) / 100;
    (
        samples_ns[p50_idx] as f64 / 1_000.0,
        samples_ns[p99_idx] as f64 / 1_000.0,
    )
}

fn emit_bench_json(
    name: &str,
    threads: usize,
    total_ops: u64,
    elapsed_ns: u64,
    p50_us: f64,
    p99_us: f64,
) {
    let ns_per_op = if total_ops > 0 {
        elapsed_ns as f64 / total_ops as f64
    } else {
        0.0
    };
    let ops_per_sec = if elapsed_ns > 0 {
        (total_ops as f64) * 1_000_000_000.0 / (elapsed_ns as f64)
    } else {
        0.0
    };
    println!(
        "CPU_BENCH_JSON: {{\"bench\":\"{name}\",\"threads\":{threads},\"total_ops\":{total_ops},\
         \"elapsed_ns\":{elapsed_ns},\"ns_per_op\":{ns_per_op:.3},\"p50_us\":{p50_us:.3},\
         \"p99_us\":{p99_us:.3},\"ops_per_sec\":{ops_per_sec:.1}}}"
    );
}

#[test]
fn smoke_cache_padded128_and_live_cpu_opts_invariants() {
    assert_eq!(std::mem::align_of::<CachePadded128<AtomicU64>>(), 128);
    assert_eq!(std::mem::size_of::<CachePadded128<AtomicU64>>(), 128);
    let _ = LiveCpuOpts::epoch();
    let _ = LiveCpuOpts::dpc_shield();
    let _ = LiveCpuOpts::cores_smt();
    let _ = LiveCpuOpts::wait_spin();
    let _ = LiveCpuOpts::built_evict_16();
}

/// 16-thread false-sharing & spatial-prefetch buddy-line contention benchmark:
/// compares packed `[AtomicU64; 16]` (8 B stride, 2 cache lines for 16 threads)
/// vs `[Align64<AtomicU64>; 16]` (64 B stride, buddy-pair adjacent)
/// vs `[CachePadded128<AtomicU64>; 16]` (128 B stride, Zen 5 L2 buddy-isolated).
#[test]
#[ignore]
fn cpu_bench_false_sharing_16t() {
    const THREADS: usize = 16;
    const BATCHES: usize = 128;
    const OPS_PER_BATCH: u64 = 16_384;
    const TOTAL_OPS_PER_THREAD: u64 = (BATCHES as u64) * OPS_PER_BATCH;
    const TOTAL_OPS: u64 = (THREADS as u64) * TOTAL_OPS_PER_THREAD;

    // 1. Packed [AtomicU64; 16] (severe false sharing: all 16 threads hammer 128 B).
    {
        static PACKED: [AtomicU64; THREADS] = [const { AtomicU64::new(0) }; THREADS];
        let barrier = Barrier::new(THREADS);
        let mut batch_samples: Vec<u64> = Vec::with_capacity(THREADS * BATCHES);
        let started = Instant::now();
        let per_thread: Vec<Vec<u64>> = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..THREADS)
                .map(|t| {
                    let b = &barrier;
                    scope.spawn(move || {
                        let mut samples = Vec::with_capacity(BATCHES);
                        let neighbor = (t + 1) % THREADS;
                        b.wait();
                        for _ in 0..BATCHES {
                            let t0 = Instant::now();
                            for step in 0..OPS_PER_BATCH {
                                let v = PACKED[neighbor].load(Ordering::Relaxed);
                                PACKED[t].fetch_add((v & 1).wrapping_add(1).wrapping_add(step & 1), Ordering::AcqRel);
                            }
                            samples.push(t0.elapsed().as_nanos() as u64);
                        }
                        samples
                    })
                })
                .collect();
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });
        let elapsed_ns = started.elapsed().as_nanos() as u64;
        for s in per_thread {
            batch_samples.extend(s);
        }
        let (p50_us, p99_us) = percentiles_us(&mut batch_samples);
        black_box(PACKED[0].load(Ordering::Relaxed));
        emit_bench_json("false_sharing_16t_packed_8b", THREADS, TOTAL_OPS, elapsed_ns, p50_us, p99_us);
    }

    // 2. Align64 [Align64<AtomicU64>; 16] (64 B stride: subject to Zen 5 128 B buddy prefetch).
    {
        static ALIGN64: [Align64<AtomicU64>; THREADS] =
            [const { Align64(AtomicU64::new(0)) }; THREADS];
        let barrier = Barrier::new(THREADS);
        let mut batch_samples: Vec<u64> = Vec::with_capacity(THREADS * BATCHES);
        let started = Instant::now();
        let per_thread: Vec<Vec<u64>> = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..THREADS)
                .map(|t| {
                    let b = &barrier;
                    scope.spawn(move || {
                        let mut samples = Vec::with_capacity(BATCHES);
                        let neighbor = t ^ 1; // Buddy line within the same 128 B spatial pair!
                        b.wait();
                        for _ in 0..BATCHES {
                            let t0 = Instant::now();
                            for step in 0..OPS_PER_BATCH {
                                let v = ALIGN64[neighbor].0.load(Ordering::Relaxed);
                                ALIGN64[t].0.fetch_add((v & 1).wrapping_add(1).wrapping_add(step & 1), Ordering::AcqRel);
                            }
                            samples.push(t0.elapsed().as_nanos() as u64);
                        }
                        samples
                    })
                })
                .collect();
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });
        let elapsed_ns = started.elapsed().as_nanos() as u64;
        for s in per_thread {
            batch_samples.extend(s);
        }
        let (p50_us, p99_us) = percentiles_us(&mut batch_samples);
        black_box(ALIGN64[0].0.load(Ordering::Relaxed));
        emit_bench_json("false_sharing_16t_align64", THREADS, TOTAL_OPS, elapsed_ns, p50_us, p99_us);
    }

    // 3. CachePadded128 [CachePadded128<AtomicU64>; 16] (full 128 B Zen 5 spatial-pair isolation).
    {
        static PAD128: [CachePadded128<AtomicU64>; THREADS] =
            [const { CachePadded128::new(AtomicU64::new(0)) }; THREADS];
        let barrier = Barrier::new(THREADS);
        let mut batch_samples: Vec<u64> = Vec::with_capacity(THREADS * BATCHES);
        let started = Instant::now();
        let per_thread: Vec<Vec<u64>> = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..THREADS)
                .map(|t| {
                    let b = &barrier;
                    scope.spawn(move || {
                        let mut samples = Vec::with_capacity(BATCHES);
                        let neighbor = t ^ 1;
                        b.wait();
                        for _ in 0..BATCHES {
                            let t0 = Instant::now();
                            for step in 0..OPS_PER_BATCH {
                                let v = PAD128[neighbor].load(Ordering::Relaxed);
                                PAD128[t].fetch_add((v & 1).wrapping_add(1).wrapping_add(step & 1), Ordering::AcqRel);
                            }
                            samples.push(t0.elapsed().as_nanos() as u64);
                        }
                        samples
                    })
                })
                .collect();
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });
        let elapsed_ns = started.elapsed().as_nanos() as u64;
        for s in per_thread {
            batch_samples.extend(s);
        }
        let (p50_us, p99_us) = percentiles_us(&mut batch_samples);
        black_box(PAD128[0].load(Ordering::Relaxed));
        emit_bench_json("false_sharing_16t_padded128", THREADS, TOTAL_OPS, elapsed_ns, p50_us, p99_us);
    }
}

/// Measures single-thread and 8-thread concurrent hot-path read latency (`< 5 ns` gate)
/// of `LiveCpuOpts` / `LiveToggle::get()` while a Present-boundary writer hot-swaps
/// `LARP_LIVE_OPT_FILE` commands concurrently.
#[test]
#[ignore]
fn cpu_bench_live_cpu_opts_hot_read_and_reload() {
    let _ = larp_core::opts::init();
    const BATCHES: usize = 200;
    const READS_PER_BATCH: u64 = 50_000;
    const TOTAL_READS: u64 = (BATCHES as u64) * READS_PER_BATCH;

    let toggle = LiveToggle::new(Runtime::DpcShield);
    // Warm first consultation in window 0.
    black_box(toggle.get());

    let mut samples = Vec::with_capacity(BATCHES);
    let started = Instant::now();
    let mut acc = 0u64;
    for _ in 0..BATCHES {
        let t0 = Instant::now();
        for _ in 0..READS_PER_BATCH {
            acc = acc.wrapping_add(u64::from(black_box(&toggle).get()));
            acc = acc.wrapping_add(u64::from(LiveCpuOpts::built_evict_16()));
        }
        samples.push(t0.elapsed().as_nanos() as u64);
    }
    let elapsed_ns = started.elapsed().as_nanos() as u64;
    black_box(acc);
    let (p50_us, p99_us) = percentiles_us(&mut samples);
    // Each inner iteration performs 2 LiveToggle::get() calls.
    emit_bench_json(
        "live_cpu_opts_steady_read_1t",
        1,
        TOTAL_READS * 2,
        elapsed_ns,
        p50_us,
        p99_us,
    );

    // Concurrent 8-reader + 1 Present-boundary command reloader stress benchmark.
    const READER_THREADS: usize = 8;
    const CONC_BATCHES: usize = 100;
    const CONC_READS_PER_BATCH: u64 = 10_000;
    let stop = AtomicBool::new(false);
    let barrier = Barrier::new(READER_THREADS + 1);
    let mut conc_samples = Vec::with_capacity(READER_THREADS * CONC_BATCHES);
    let conc_started = Instant::now();
    std::thread::scope(|scope| {
        let writer_b = &barrier;
        let stop_ref = &stop;
        scope.spawn(move || {
            let _ = Registry::new("");
            writer_b.wait();
            let mut wid = 1u64;
            while !stop_ref.load(Ordering::Relaxed) {
                let b = wid & 1;
                let cmd = Command::parse(&format!(
                    "window_id={wid}\nopts=LARP-DPC-SHIELD={b},LARP-CORES-SMT={b},LARP-WAIT-SPIN={b}"
                ))
                .unwrap();
                black_box(larp_core::opts::apply(&cmd));
                wid += 1;
                std::thread::yield_now();
            }
            // Restore clean empty overrides at end of bench.
            let reset = Command::parse(&format!("window_id={wid}\nopts=")).unwrap();
            let _ = larp_core::opts::apply(&reset);
        });

        let handles: Vec<_> = (0..READER_THREADS)
            .map(|_| {
                let b = &barrier;
                scope.spawn(move || {
                    let mut loc = Vec::with_capacity(CONC_BATCHES);
                    let mut sum = 0u64;
                    b.wait();
                    for _ in 0..CONC_BATCHES {
                        let t0 = Instant::now();
                        for _ in 0..CONC_READS_PER_BATCH {
                            sum = sum
                                .wrapping_add(u64::from(LiveCpuOpts::dpc_shield()))
                                .wrapping_add(u64::from(LiveCpuOpts::cores_smt()))
                                .wrapping_add(u64::from(LiveCpuOpts::wait_spin()));
                        }
                        loc.push(t0.elapsed().as_nanos() as u64);
                    }
                    black_box(sum);
                    loc
                })
            })
            .collect();

        for h in handles {
            conc_samples.extend(h.join().unwrap());
        }
        stop.store(true, Ordering::Relaxed);
    });
    let conc_elapsed_ns = conc_started.elapsed().as_nanos() as u64;
    let (cp50, cp99) = percentiles_us(&mut conc_samples);
    emit_bench_json(
        "live_cpu_opts_8t_concurrent_hot_reload",
        READER_THREADS,
        (READER_THREADS as u64) * (CONC_BATCHES as u64) * CONC_READS_PER_BATCH * 3,
        conc_elapsed_ns,
        cp50,
        cp99,
    );
}

/// Benchmarks `Built` 512-entry (`20 KiB` `Option<[u64; 4]>`) per-reset churn:
/// raw `a3e5531` `4 KiB` immediate-drop cutoff vs `W7-BUILT-EVICT-16` 16-reset hysteresis.
#[test]
#[ignore]
fn cpu_bench_built_512_reset_churn() {
    const BATCHES: usize = 100;
    const RESETS_PER_BATCH: usize = 64;
    const ENTRIES: usize = 512; // 512 * 40 B = 20,480 B (> 4 KiB cutoff, <= 64 KiB active cap)
    const TOTAL_RESETS: u64 = (BATCHES * RESETS_PER_BATCH) as u64;

    // 1. Old 4 KiB immediate drop on every command-list reset.
    {
        let mut records: Vec<Option<[u64; 4]>> = Vec::new();
        let mut samples = Vec::with_capacity(BATCHES);
        let started = Instant::now();
        for _ in 0..BATCHES {
            let t0 = Instant::now();
            for step in 0..RESETS_PER_BATCH {
                records.resize(ENTRIES, Some([step as u64, 1, 2, 3]));
                black_box(records.as_ptr());
                if records.capacity() * std::mem::size_of::<Option<[u64; 4]>>() > (4 << 10) {
                    records = Vec::new();
                } else {
                    records.clear();
                }
            }
            samples.push(t0.elapsed().as_nanos() as u64);
        }
        let elapsed_ns = started.elapsed().as_nanos() as u64;
        let (p50, p99) = percentiles_us(&mut samples);
        emit_bench_json(
            "built_512_reset_old_4k_drop",
            1,
            TOTAL_RESETS,
            elapsed_ns,
            p50,
            p99,
        );
    }

    // 2. W7-BUILT-EVICT-16 hysteresis (64 KiB active cap while used, 0 B after >= 16 idle resets).
    {
        let mut records: Vec<Option<[u64; 4]>> = Vec::new();
        let mut samples = Vec::with_capacity(BATCHES);
        let started = Instant::now();
        for _ in 0..BATCHES {
            let t0 = Instant::now();
            for step in 0..RESETS_PER_BATCH {
                records.resize(ENTRIES, Some([step as u64, 1, 2, 3]));
                black_box(records.as_ptr());
                if records.capacity() * std::mem::size_of::<Option<[u64; 4]>>() > (64 << 10) {
                    records = Vec::new();
                } else {
                    records.clear();
                }
            }
            samples.push(t0.elapsed().as_nanos() as u64);
        }
        let elapsed_ns = started.elapsed().as_nanos() as u64;
        let (p50, p99) = percentiles_us(&mut samples);
        emit_bench_json(
            "built_512_reset_w7_evict16_active",
            1,
            TOTAL_RESETS,
            elapsed_ns,
            p50,
            p99,
        );
    }
}

/// Build a single-cycle Sattolo permutation over `num_lines` 64-byte cache lines
/// inside `buf` (`buf.len() >= num_lines * 64`). Every hop dereferences a dependent
/// 64-byte-aligned `u32` line index across the working set, defeating hardware
/// spatial/stream prefetchers and isolating L3 + dTLB page-walk latency (`ns/step`).
fn init_cyclic_pointer_chase(buf: &mut [u8], num_lines: usize) {
    assert!(num_lines > 1 && buf.len() >= num_lines * 64);
    let mut perm: Vec<u32> = (0..num_lines as u32).collect();
    let mut rng = 0x9E37_79B9_7F4A_7C15_u64;
    for i in (1..num_lines).rev() {
        // SplitMix64 step for deterministic Sattolo single-cycle permutation.
        rng = rng.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = rng;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^= z >> 31;
        let j = (z as usize) % i; // strictly `< i` guarantees a single cycle of length `num_lines`
        perm.swap(i, j);
    }
    let base = buf.as_mut_ptr().cast::<u64>();
    for idx in 0..num_lines {
        let from = perm[idx] as usize;
        let to = perm[(idx + 1) % num_lines] as u64;
        // SAFETY: `from < num_lines` and `buf` holds at least `num_lines * 8` `u64` words.
        unsafe {
            base.add(from * 8).write(to);
        }
    }
}

fn run_pointer_chase_batches(buf: &[u8], batches: usize, steps_per_batch: usize) -> (u64, f64, f64) {
    let base = buf.as_ptr().cast::<u64>();
    let mut cur = 0usize;
    // Warm L3 / TLB state once before timing.
    for _ in 0..steps_per_batch {
        // SAFETY: `cur` comes from the closed permutation `[0, num_lines)`.
        cur = unsafe { *base.add(cur * 8) } as usize;
    }
    let mut samples = Vec::with_capacity(batches);
    let started = Instant::now();
    for _ in 0..batches {
        let t0 = Instant::now();
        for _ in 0..steps_per_batch {
            // SAFETY: `cur` stays inside `[0, num_lines)`.
            cur = unsafe { *base.add(cur * 8) } as usize;
        }
        samples.push(t0.elapsed().as_nanos() as u64);
    }
    black_box(cur);
    let elapsed_ns = started.elapsed().as_nanos() as u64;
    let (p50_us, p99_us) = percentiles_us(&mut samples);
    (elapsed_ns, p50_us, p99_us)
}

/// Large-array random-walk dTLB / latency microbenchmark (`64 MiB` pointer-chase `ns/step`):
/// compares `256 KiB` (64 x 4 KiB pages, L1-dTLB resident) vs `64 MiB` forced 4 KiB pages
/// (16,384 x 4 KiB pages, dTLB-miss bound) vs `64 MiB` `VirtualBuffer` 2 MiB `MEM_LARGE_PAGES`
/// path (32 x 2 MiB pages when `SeLockMemoryPrivilege` is granted, graceful 4 KiB fallback under Wine).
#[test]
#[ignore]
fn cpu_bench_tlb_pointer_chase_64mib() {
    use larp_core::large_pages::{MEM_COMMIT_FLAG, MEM_RESERVE_FLAG, VirtualBuffer};

    const L1_DTLB_BYTES: usize = 256 << 10; // 64 x 4 KiB pages = 4,096 cache lines
    const ARENA_BYTES: usize = 64 << 20; // 16,384 x 4 KiB pages or 32 x 2 MiB pages = 1,048,576 cache lines
    const BATCHES: usize = 64;
    const STEPS_PER_BATCH: usize = 32_768;
    const TOTAL_STEPS: u64 = (BATCHES * STEPS_PER_BATCH) as u64;

    // 1. 256 KiB L1-dTLB resident baseline (64 x 4 KiB pages).
    {
        let mut l1_buf = VirtualBuffer::alloc_with_options(
            L1_DTLB_BYTES,
            false,
            MEM_RESERVE_FLAG | MEM_COMMIT_FLAG,
            false,
        )
        .expect("256 KiB 4K buffer");
        init_cyclic_pointer_chase(&mut l1_buf, L1_DTLB_BYTES / 64);
        let (elapsed_ns, p50_us, p99_us) = run_pointer_chase_batches(&l1_buf, BATCHES, STEPS_PER_BATCH);
        emit_bench_json("tlb_pointer_chase_256kib_l1dtlb_1t", 1, TOTAL_STEPS, elapsed_ns, p50_us, p99_us);
    }

    // 2. 64 MiB forced 4 KiB pages (16,384 pages -> L1/L2 dTLB thrash).
    let ns_4k = {
        let mut buf_4k = VirtualBuffer::alloc_with_options(
            ARENA_BYTES,
            false,
            MEM_RESERVE_FLAG | MEM_COMMIT_FLAG,
            false,
        )
        .expect("64 MiB 4K buffer");
        assert!(!buf_4k.is_large_page());
        init_cyclic_pointer_chase(&mut buf_4k, ARENA_BYTES / 64);
        let (elapsed_ns, p50_us, p99_us) = run_pointer_chase_batches(&buf_4k, BATCHES, STEPS_PER_BATCH);
        emit_bench_json("tlb_pointer_chase_64mib_4k_pages_1t", 1, TOTAL_STEPS, elapsed_ns, p50_us, p99_us);
        elapsed_ns as f64 / TOTAL_STEPS as f64
    };

    // 3. 64 MiB VirtualBuffer requesting 2 MiB MEM_LARGE_PAGES (with graceful 4 KiB fallback).
    {
        let mut buf_lp = VirtualBuffer::alloc_with_options(
            ARENA_BYTES,
            true,
            MEM_RESERVE_FLAG | MEM_COMMIT_FLAG,
            false,
        )
        .expect("64 MiB large-page-preferred buffer");
        let large_active = buf_lp.is_large_page();
        init_cyclic_pointer_chase(&mut buf_lp, ARENA_BYTES / 64);
        let (elapsed_ns, p50_us, p99_us) = run_pointer_chase_batches(&buf_lp, BATCHES, STEPS_PER_BATCH);
        let ns_lp = elapsed_ns as f64 / TOTAL_STEPS as f64;
        println!(
            "LARGE_PAGES_64MIB_BENCH: large_page_active={large_active} ns_per_step_4k={ns_4k:.3} ns_per_step_pref_2m={ns_lp:.3}"
        );
        emit_bench_json("tlb_pointer_chase_64mib_pref_2m_1t", 1, TOTAL_STEPS, elapsed_ns, p50_us, p99_us);
    }
}
