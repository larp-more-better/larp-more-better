//! Non-in-game GPU/CPU command-path microbenchmarks:
//! 1. `cpu_bench_pso_catalog_3000`: Realistic `3,000`-PSO (`created-shaders.bin` +
//!    `created-pipelines.bin` + `warm-manifest-v1.bin`) parse, `GraphicsState`
//!    deduplication, and warm-manifest lookup benchmark (`us` & heap bytes before vs after),
//!    strictly asserting 100% 32-hex pipeline key parity across all 3,000 recipes!
//! 2. `cpu_bench_static_table_pack_10k_8t`: `10,000 draws x 8 threads` (`75%` static
//!    material hit rate, `25%` dynamic transient tables) comparing uncached per-slot
//!    `descriptor::view` + `table_constants` + shift-pack chasing against
//!    `StaticTablePackCache` contiguous `64 B` cache-line SIMD strip copies + cached CBV VAs!

use std::hint::black_box;
use std::sync::Barrier;
use std::time::Instant;

use larp_gpu::pipeline::catalog_bench_api;
use larp_gpu::promo_prep::{
    PackRefusal, StaticTableBuildInput, StaticTableKey, StaticTablePackCache,
    build_heap_promo_cbv, hash_guest_records, resolve_heap_word_va,
};

fn percentiles_us(samples_ns: &mut [u64]) -> (f64, f64) {
    if samples_ns.is_empty() {
        return (0.0, 0.0);
    }
    samples_ns.sort_unstable();
    let p50_idx = (samples_ns.len() - 1) / 2;
    let p99_idx = ((samples_ns.len() * 99) / 100).min(samples_ns.len() - 1);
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
fn smoke_s6_catalog_key_parity_and_static_table_pack() {
    let (shaders_bin, pipelines_bin) = catalog_bench_api::synthesize_realistic_catalog(64, 16, 8);
    let (legacy_keys, legacy_heap) = catalog_bench_api::legacy_parse_and_key(&shaders_bin, &pipelines_bin);
    let (zc_keys, unique_states, zc_heap) = catalog_bench_api::zerocopy_parse_and_key(&shaders_bin, &pipelines_bin);
    assert_eq!(legacy_keys.len(), 64);
    assert_eq!(legacy_keys, zc_keys, "100% binary format & pipeline cache-key parity");
    assert!(unique_states <= 8);
    assert!(zc_heap < legacy_heap, "zero-copy + deduplicated GraphicsStates allocates strictly less heap");
}

/// Realistic `3,000`-PSO catalog parse, `GraphicsState` deduplication, & warm-manifest lookup
/// benchmark under Wine (`us` & heap bytes before vs after).
///
/// Catalog mix mirrors real title captures:
/// - `3,000` PSO recipes (`2,550` graphics stream PSOs + `450` compute PSOs)
/// - `450` distinct shader containers in `created-shaders.bin`
/// - `120` distinct `GraphicsState` layouts (input layouts with semantic strings + blend +
///   rasterizer + depth-stencil + RT formats) shared across the `2,550` graphics PSOs.
#[test]
#[ignore]
fn cpu_bench_pso_catalog_3000() {
    const RECIPES: usize = 3_000;
    const SHADERS: usize = 450;
    const UNIQUE_STATES: usize = 120;
    const ROUNDS: usize = 32;

    let (shaders_bin, pipelines_bin) =
        catalog_bench_api::synthesize_realistic_catalog(RECIPES, SHADERS, UNIQUE_STATES);

    // Verify 100% key identity across all 3,000 recipes before timing!
    let (legacy_keys, legacy_heap_bytes) =
        catalog_bench_api::legacy_parse_and_key(&shaders_bin, &pipelines_bin);
    let (zc_keys, unique_states_seen, zc_heap_bytes) =
        catalog_bench_api::zerocopy_parse_and_key(&shaders_bin, &pipelines_bin);
    assert_eq!(legacy_keys.len(), RECIPES);
    assert_eq!(
        legacy_keys, zc_keys,
        "3,000-PSO catalog keys must be 100% bit-identical before vs after"
    );

    // Build warm-manifest-v1.bin image for the 3,000 keys.
    let identity = [0x42u8; 32];
    let manifest_bytes = catalog_bench_api::encode_warm_manifest_for_keys(&identity, &zc_keys);

    // 1. Legacy pre-#1997/#2007 parse + per-recipe Box<GraphicsState> + uncached describe() + key_of.
    let legacy_us = {
        let mut samples = Vec::with_capacity(ROUNDS);
        let started = Instant::now();
        for _ in 0..ROUNDS {
            let t0 = Instant::now();
            let (keys, bytes) = catalog_bench_api::legacy_parse_and_key(&shaders_bin, &pipelines_bin);
            black_box((keys.len(), bytes));
            samples.push(t0.elapsed().as_nanos() as u64);
        }
        let elapsed_ns = started.elapsed().as_nanos() as u64;
        let (p50, p99) = percentiles_us(&mut samples);
        emit_bench_json(
            "pso_catalog_3000_legacy_parse_key_1t",
            1,
            (ROUNDS * RECIPES) as u64,
            elapsed_ns,
            p50,
            p99,
        );
        p50
    };

    // 2. Ported #1997 + #2007 zero-copy `visit_listed` + `u64` `ListedShaders` + deduplicated `GraphicsStates`.
    let zerocopy_us = {
        let mut samples = Vec::with_capacity(ROUNDS);
        let started = Instant::now();
        for _ in 0..ROUNDS {
            let t0 = Instant::now();
            let (keys, states, bytes) =
                catalog_bench_api::zerocopy_parse_and_key(&shaders_bin, &pipelines_bin);
            black_box((keys.len(), states, bytes));
            samples.push(t0.elapsed().as_nanos() as u64);
        }
        let elapsed_ns = started.elapsed().as_nanos() as u64;
        let (p50, p99) = percentiles_us(&mut samples);
        emit_bench_json(
            "pso_catalog_3000_zerocopy_seeded_1t",
            1,
            (ROUNDS * RECIPES) as u64,
            elapsed_ns,
            p50,
            p99,
        );
        p50
    };

    // 3. Ported #2007 warm-manifest decode + 3,000 pipeline blob-name lookups (`warm-manifest-v1.bin`).
    let manifest_us = {
        let mut samples = Vec::with_capacity(ROUNDS);
        let started = Instant::now();
        for _ in 0..ROUNDS {
            let t0 = Instant::now();
            let hits =
                catalog_bench_api::decode_and_lookup_warm_manifest(&manifest_bytes, &identity, &zc_keys);
            assert_eq!(hits, RECIPES);
            samples.push(t0.elapsed().as_nanos() as u64);
        }
        let elapsed_ns = started.elapsed().as_nanos() as u64;
        let (p50, p99) = percentiles_us(&mut samples);
        emit_bench_json(
            "pso_catalog_3000_warm_manifest_lookup_1t",
            1,
            (ROUNDS * RECIPES) as u64,
            elapsed_ns,
            p50,
            p99,
        );
        p50
    };

    println!(
        "PSO_CATALOG_3000_BENCH: legacy_p50_us={legacy_us:.1} zerocopy_p50_us={zerocopy_us:.1} \
         warm_manifest_p50_us={manifest_us:.1} speedup_parse={:.2}x legacy_heap_bytes={legacy_heap_bytes} \
         zerocopy_heap_bytes={zc_heap_bytes} heap_reduction={:.2}x unique_states={unique_states_seen}",
        legacy_us / zerocopy_us.max(0.001),
        legacy_heap_bytes as f64 / (zc_heap_bytes.max(1) as f64),
    );
}

/// `10,000 draws x 8 threads` (`75%` static material hit rate, `25%` dynamic per-draw transient tables)
/// benchmark comparing uncached per-slot `descriptor::view` + `table_constants` + shift-pack chasing
/// against `StaticTablePackCache` (`64 B` cache-line SIMD strip `memcpy` + pre-resolved CBV VAs).
#[test]
#[ignore]
fn cpu_bench_static_table_pack_10k_8t() {
    const THREADS: usize = 8;
    const DRAWS_PER_THREAD: usize = 10_000;
    const ROUNDS: usize = 24;
    const SLOTS_PER_TABLE: usize = 32; // 32 words = 128 B = two 64 B cache-line strips per material table
    const STATIC_MATERIALS: usize = 256;
    const TOTAL_DRAWS: u64 = (THREADS * DRAWS_PER_THREAD * ROUNDS) as u64;
    const CARD_VA: u64 = 0x1_0000_0000;
    const CARD_LEN: u64 = 64 << 20;
    const HEAP_KEY: usize = 0x51A7_1C00;
    const HEAP_EPOCH: u64 = 7;

    // Synthesize 256 static 32-slot material descriptor tables (each slot is a 32-byte `[u64; 4]` guest record)
    // plus a simulated host view-shift lookup table (`8,192` staged slots).
    let shifts_table: Vec<u8> = (0..8_192).map(|i| ((i * 7) & 3) as u8).collect();
    let static_records: Vec<[[u64; 4]; SLOTS_PER_TABLE]> = (0..STATIC_MATERIALS)
        .map(|m| {
            std::array::from_fn(|s| {
                let base = ((m * 37 + s * 13) & 8_191) as u64;
                [
                    0x8000_0000_0000_0000 | base,
                    0x0001_0000_0000_0100 + ((m as u64) << 12) + ((s as u64) << 6),
                    256,
                    (s as u64) ^ 0x55AA_1234,
                ]
            })
        })
        .collect();
    let static_keys: Vec<StaticTableKey> = static_records
        .iter()
        .enumerate()
        .map(|(m, recs)| StaticTableKey {
            guest_table_hash: hash_guest_records(0xABCD_0000 + m as u64, recs),
            heap_key: HEAP_KEY,
            word_len: SLOTS_PER_TABLE as u32,
        })
        .collect();

    // Exact per-slot uncached walk helper (models `State::stand` + striped `descriptor::view` RwLock lookup
    // + `write_table_words` shift packing + `resolve_heap_word_va` promoted CBV resolution).
    let view_stripes: [std::sync::RwLock<[u32; 128]>; 64] = std::array::from_fn(|s| {
        std::sync::RwLock::new(std::array::from_fn(|k| ((s * 128 + k) as u32) | 0x0010_0000))
    });
    let uncached_walk = |recs: &[[u64; 4]; SLOTS_PER_TABLE], out_words: &mut [u32; SLOTS_PER_TABLE]| -> u64 {
        let mut cbv_va_acc = 0u64;
        for s in 0..SLOTS_PER_TABLE {
            let rec = black_box(recs[s]);
            let mix = rec[0]
                .wrapping_mul(0x9E37_79B9_7F4A_7C15)
                .wrapping_add(rec[1] ^ rec[3].rotate_left(17));
            let staged_slot = ((mix >> 12) as usize) & 8_191;
            let stripe_guard = view_stripes[staged_slot >> 7].read().unwrap();
            let raw_word = stripe_guard[staged_slot & 127];
            drop(stripe_guard);
            let shift = u32::from(shifts_table[staged_slot] & 3);
            out_words[s] = raw_word | (shift << 29);
            if s < 2 {
                let heap_word = 0x8000_0000 | (((staged_slot as u32) * 16) & 0x3FFF);
                if let Ok((va, delta)) = resolve_heap_word_va(CARD_VA, CARD_LEN, heap_word, 256) {
                    cbv_va_acc ^= va.wrapping_add(u64::from(delta));
                }
            }
        }
        cbv_va_acc
    };

    // Parity check on material 0 before timing!
    let cache = StaticTablePackCache::new();
    {
        let mut ref_words = [0u32; SLOTS_PER_TABLE];
        let ref_cbv = uncached_walk(&static_records[0], &mut ref_words);
        let mut got_words = [0u32; SLOTS_PER_TABLE];
        let mut got_cbv = 0u64;
        cache
            .with_or_try_pack(
                static_keys[0],
                HEAP_EPOCH,
                0,
                || {
                    let mut raw_words = Vec::with_capacity(SLOTS_PER_TABLE);
                    let mut shifted_words = Vec::with_capacity(SLOTS_PER_TABLE);
                    let mut has_shift = false;
                    let mut cbvs = Vec::with_capacity(2);
                    for s in 0..SLOTS_PER_TABLE {
                        let rec = static_records[0][s];
                        let mix = rec[0]
                            .wrapping_mul(0x9E37_79B9_7F4A_7C15)
                            .wrapping_add(rec[1] ^ rec[3].rotate_left(17));
                        let staged_slot = ((mix >> 12) as usize) & 8_191;
                        let stripe_guard = view_stripes[staged_slot >> 7].read().unwrap();
                        let raw_word = stripe_guard[staged_slot & 127];
                        drop(stripe_guard);
                        let shift = u32::from(shifts_table[staged_slot] & 3);
                        has_shift |= shift != 0;
                        raw_words.push(raw_word);
                        shifted_words.push(raw_word | (shift << 29));
                        if s < 2 {
                            let heap_word = 0x8000_0000 | (((staged_slot as u32) * 16) & 0x3FFF);
                            cbvs.push(build_heap_promo_cbv(
                                s as u16,
                                s as u8,
                                256,
                                CARD_VA,
                                CARD_LEN,
                                heap_word,
                                rec[1],
                                256,
                            ));
                        }
                    }
                    Ok(StaticTableBuildInput {
                        raw_words,
                        shift_packed_words: Some(shifted_words),
                        has_shift,
                        entries_meta: vec![0; SLOTS_PER_TABLE],
                        bytes_slots: Vec::new(),
                        at_map: vec![1; SLOTS_PER_TABLE],
                        cbvs,
                        guest_records: Vec::new(),
                    })
                },
                |packed| {
                    packed.copy_words_into_slice(&mut got_words, true);
                    for c in &*packed.cbvs {
                        if let Ok(b) = c.outcome {
                            got_cbv ^= b.va.wrapping_add(u64::from(b.delta));
                        }
                    }
                },
            )
            .unwrap();
        assert_eq!(got_words, ref_words, "packed 64B strips must match uncached slot walk bit-for-bit");
        assert_eq!(got_cbv, ref_cbv, "pre-resolved promoted CBV VAs must match uncached walk");
        cache.clear();
    }

    // 1. Baseline: Uncached per-slot walk across 10,000 draws x 8 threads.
    let (base_ms, base_mops) = {
        let barrier = Barrier::new(THREADS);
        let mut round_samples = Vec::with_capacity(THREADS * ROUNDS);
        let started = Instant::now();
        std::thread::scope(|scope| {
            let handles: Vec<_> = (0..THREADS)
                .map(|tid| {
                    let barrier = &barrier;
                    let static_records = &static_records;
                    scope.spawn(move || {
                        let mut samples = Vec::with_capacity(ROUNDS);
                        let mut scratch = [0u32; SLOTS_PER_TABLE];
                        let mut checksum = 0u64;
                        barrier.wait();
                        for r in 0..ROUNDS {
                            let t0 = Instant::now();
                            for d in 0..DRAWS_PER_THREAD {
                                let mat = (d * 5 + tid * 17 + r) & (STATIC_MATERIALS - 1);
                                if (d & 3) != 3 {
                                    // 75% static material table
                                    checksum ^= uncached_walk(&static_records[mat], &mut scratch);
                                } else {
                                    // 25% dynamic transient table
                                    let mut dyn_rec = static_records[mat];
                                    dyn_rec[0][0] ^= (d as u64) + 1;
                                    checksum ^= uncached_walk(&dyn_rec, &mut scratch);
                                }
                                checksum ^= u64::from(scratch[d & (SLOTS_PER_TABLE - 1)]);
                            }
                            samples.push(t0.elapsed().as_nanos() as u64);
                        }
                        black_box(checksum);
                        samples
                    })
                })
                .collect();
            for h in handles {
                round_samples.extend(h.join().unwrap());
            }
        });
        let elapsed_ns = started.elapsed().as_nanos() as u64;
        let (p50, p99) = percentiles_us(&mut round_samples);
        emit_bench_json(
            "static_table_pack_uncached_walk_10k_8t",
            THREADS,
            TOTAL_DRAWS,
            elapsed_ns,
            p50,
            p99,
        );
        let ms_per_round = (elapsed_ns as f64 / 1_000_000.0) / ROUNDS as f64;
        let mops = (TOTAL_DRAWS as f64) / (elapsed_ns as f64 / 1_000.0);
        (ms_per_round, mops)
    };

    // 2. Optimized: StaticTablePackCache (75% static material hit -> 64B strip SIMD memcpy + cached CBV VA;
    //    25% dynamic transient table -> refused/bypassed to uncached walk).
    let (opt_ms, opt_mops) = {
        let barrier = Barrier::new(THREADS);
        let mut round_samples = Vec::with_capacity(THREADS * ROUNDS);
        let started = Instant::now();
        std::thread::scope(|scope| {
            let handles: Vec<_> = (0..THREADS)
                .map(|tid| {
                    let barrier = &barrier;
                    let cache = &cache;
                    let static_records = &static_records;
                    let static_keys = &static_keys;
                    let shifts_table = &shifts_table;
                    let view_stripes = &view_stripes;
                    scope.spawn(move || {
                        let mut samples = Vec::with_capacity(ROUNDS);
                        let mut scratch = [0u32; SLOTS_PER_TABLE];
                        let mut checksum = 0u64;
                        barrier.wait();
                        for r in 0..ROUNDS {
                            let t0 = Instant::now();
                            for d in 0..DRAWS_PER_THREAD {
                                let mat = (d * 5 + tid * 17 + r) & (STATIC_MATERIALS - 1);
                                if (d & 3) != 3 {
                                    // 75% static material table -> zero-Arc TLS L1 StaticTablePackCache hit!
                                    cache
                                        .with_or_try_pack(
                                            static_keys[mat],
                                            HEAP_EPOCH,
                                            0,
                                            || {
                                                let recs = &static_records[mat];
                                                let mut raw_words = Vec::with_capacity(SLOTS_PER_TABLE);
                                                let mut shifted_words = Vec::with_capacity(SLOTS_PER_TABLE);
                                                let mut has_shift = false;
                                                let mut cbvs = Vec::with_capacity(2);
                                                for s in 0..SLOTS_PER_TABLE {
                                                    let rec = recs[s];
                                                    let mix = rec[0]
                                                        .wrapping_mul(0x9E37_79B9_7F4A_7C15)
                                                        .wrapping_add(rec[1] ^ rec[3].rotate_left(17));
                                                    let staged_slot = ((mix >> 12) as usize) & 8_191;
                                                    let stripe_guard = view_stripes[staged_slot >> 7].read().unwrap();
                                                    let raw_word = stripe_guard[staged_slot & 127];
                                                    drop(stripe_guard);
                                                    let shift = u32::from(shifts_table[staged_slot] & 3);
                                                    has_shift |= shift != 0;
                                                    raw_words.push(raw_word);
                                                    shifted_words.push(raw_word | (shift << 29));
                                                    if s < 2 {
                                                        let heap_word =
                                                            0x8000_0000 | (((staged_slot as u32) * 16) & 0x3FFF);
                                                        cbvs.push(build_heap_promo_cbv(
                                                            s as u16,
                                                            s as u8,
                                                            256,
                                                            CARD_VA,
                                                            CARD_LEN,
                                                            heap_word,
                                                            rec[1],
                                                            256,
                                                        ));
                                                    }
                                                }
                                                Ok::<StaticTableBuildInput, PackRefusal>(StaticTableBuildInput {
                                                    raw_words,
                                                    shift_packed_words: Some(shifted_words),
                                                    has_shift,
                                                    entries_meta: vec![0; SLOTS_PER_TABLE],
                                                    bytes_slots: Vec::new(),
                                                    at_map: vec![1; SLOTS_PER_TABLE],
                                                    cbvs,
                                                    guest_records: Vec::new(),
                                                })
                                            },
                                            |packed| {
                                                packed.copy_words_into_slice(&mut scratch, true);
                                                for c in &*packed.cbvs {
                                                    if let Ok(b) = c.outcome {
                                                        checksum ^= b.va.wrapping_add(u64::from(b.delta));
                                                    }
                                                }
                                            },
                                        )
                                        .unwrap();
                                } else {
                                    // 25% dynamic transient table -> per-draw uncached walk
                                    let mut dyn_rec = static_records[mat];
                                    dyn_rec[0][0] ^= (d as u64) + 1;
                                    checksum ^= uncached_walk(&dyn_rec, &mut scratch);
                                }
                                checksum ^= u64::from(scratch[d & (SLOTS_PER_TABLE - 1)]);
                            }
                            samples.push(t0.elapsed().as_nanos() as u64);
                        }
                        cache.flush_thread_stats();
                        black_box(checksum);
                        samples
                    })
                })
                .collect();
            for h in handles {
                round_samples.extend(h.join().unwrap());
            }
        });
        let elapsed_ns = started.elapsed().as_nanos() as u64;
        let (p50, p99) = percentiles_us(&mut round_samples);
        emit_bench_json(
            "static_table_pack_cached_64b_10k_8t",
            THREADS,
            TOTAL_DRAWS,
            elapsed_ns,
            p50,
            p99,
        );
        let ms_per_round = (elapsed_ns as f64 / 1_000_000.0) / ROUNDS as f64;
        let mops = (TOTAL_DRAWS as f64) / (elapsed_ns as f64 / 1_000.0);
        (ms_per_round, mops)
    };

    let stats = cache.stats();
    println!(
        "STATIC_TABLE_PACK_10K_8T_BENCH: uncached_ms={base_ms:.3} ({base_mops:.2} Mops/s) \
         cached_ms={opt_ms:.3} ({opt_mops:.2} Mops/s) speedup={:.2}x \
         l1_hits={} l2_hits={} misses={}",
        base_ms / opt_ms.max(0.000_1),
        stats.hits_l1,
        stats.hits_l2,
        stats.misses,
    );
}
