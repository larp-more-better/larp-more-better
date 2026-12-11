//! Prototype M1 host-prep primitives for SRT / PROMO CPU flattening
//! (`srt-promo-cpu-flattening-arch.md` §0.3, §4.2, §5 M1):
//!
//! 1. [`BuiltPromoCache`]: caches resolved promoted CBV GPU VAs and deltas inside
//!    `Built` per `(table_gen, counts, writes)` and resolves heap-form words in
//!    O(1) arithmetic (`card + (w & 0x7FFF_FFFF) * 16`), eliminating per-draw
//!    `descriptor::view` + `table_constants` walks across 10-12k driving draws.
//! 2. [`TlsPromoStagingArena`]: per-recording-thread 1 MiB bump-allocated
//!    staging arena replacing SV2's global `card_promoted` mutex during
//!    command-list recording, flushed/retired at submit.
//! 3. [`ListV2Patches`]: lock-free per-command-list `V2Patches` buffer merged
//!    at submit under a single `V2_SHIFT_WRITES` epoch read.

use std::cell::RefCell;

pub use crate::table_pack_cache::*;

pub const PROMO_ROW: u64 = 16;
pub const PROMO_ALIGN: u64 = 256;
pub const MAX_PROMO_END: u32 = 65_280;
pub const STAGING_CHUNK_BYTES: u64 = 1 << 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PromotionRefusal {
    Bounds,
    Heap,
    Table,
    Kind,
    Storage,
    Copy,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PromotedBinding {
    pub va: u64,
    pub delta: u32,
    pub staged: bool,
    pub padded: bool,
}

/// Keyed entry stored in `Built` so repeat draws on an unchanged descriptor
/// table skip `descriptor::view` + `table_constants` completely.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CachedPromoSlot {
    pub user_slot: u8,
    pub list_entry: u32,
    pub register: u8,
    pub fixed_end: u32,
    pub outcome: Result<PromotedBinding, PromotionRefusal>,
}

/// Generation stamp matching `Built`'s `Counts` + `writes`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PromoEpoch {
    pub table_gen: u64,
    pub moved: u64,
    pub buffers: u64,
    pub objects: u64,
    pub writes: u64,
}

/// O(1) heap-form promoted CBV VA computation (`card_va + (word & 0x7FFF_FFFF) * 16`),
/// returning aligned `(base_va, row_delta)` when within `[offset, offset + fixed_end) <= limit`.
#[inline]
pub fn resolve_heap_word_va(
    card_va: u64,
    card_len: u64,
    word: u32,
    fixed_end: u32,
) -> Result<(u64, u32), PromotionRefusal> {
    if fixed_end == 0 || fixed_end > MAX_PROMO_END {
        return Err(PromotionRefusal::Bounds);
    }
    let units = u64::from(word & 0x7FFF_FFFF);
    let offset = units * PROMO_ROW;
    let reach = u64::from(fixed_end).next_multiple_of(PROMO_ROW);
    let end = offset.checked_add(reach).ok_or(PromotionRefusal::Bounds)?;
    if end > card_len {
        return Err(PromotionRefusal::Bounds);
    }
    let addr = card_va + offset;
    let aligned_va = addr & !(PROMO_ALIGN - 1);
    let delta = ((addr & (PROMO_ALIGN - 1)) / PROMO_ROW) as u32;
    if u64::from(delta) * PROMO_ROW + reach > u64::from(MAX_PROMO_END) + PROMO_ALIGN {
        return Err(PromotionRefusal::Bounds);
    }
    Ok((aligned_va, delta))
}

/// Per-`Built` cache of promoted CBV resolutions, eliminating per-draw
/// `descriptor::view` and `table_constants` walks without any per-draw heap
/// allocations.
#[derive(Default)]
pub struct BuiltPromoCache {
    epoch: PromoEpoch,
    slots: Vec<CachedPromoSlot>,
}

impl BuiltPromoCache {
    pub fn invalidate_if_stale(&mut self, epoch: PromoEpoch) {
        if self.epoch != epoch {
            self.slots.clear();
            self.epoch = epoch;
        }
    }

    #[inline]
    pub fn get_or_resolve(
        &mut self,
        epoch: PromoEpoch,
        user_slot: u8,
        list_entry: u32,
        register: u8,
        fixed_end: u32,
        resolve: impl FnOnce() -> Result<PromotedBinding, PromotionRefusal>,
    ) -> Result<PromotedBinding, PromotionRefusal> {
        self.invalidate_if_stale(epoch);
        if let Some(hit) = self.slots.iter().find(|s| {
            s.user_slot == user_slot
                && s.list_entry == list_entry
                && s.register == register
                && s.fixed_end == fixed_end
        }) {
            return hit.outcome;
        }
        let outcome = resolve();
        self.slots.push(CachedPromoSlot {
            user_slot,
            list_entry,
            register,
            fixed_end,
            outcome,
        });
        outcome
    }

    pub fn len(&self) -> usize {
        self.slots.len()
    }
}

/// Minimal Sent-cache dedup for `(compute, param)` -> last bound GPU VA.
#[derive(Default)]
pub struct SentCbvDedup {
    last_va: Vec<u64>,
}

impl SentCbvDedup {
    #[inline]
    pub fn needs_set(&mut self, param: usize, va: u64) -> bool {
        if self.last_va.len() <= param {
            self.last_va.resize(param + 1, 0);
        }
        if self.last_va[param] == va && va != 0 {
            return false;
        }
        self.last_va[param] = va;
        true
    }

    pub fn reset(&mut self) {
        self.last_va.fill(0);
    }
}

/// A per-recording-thread 1 MiB bump-allocated staging chunk descriptor
/// replacing SV2's global `card_promoted` mutex.
#[derive(Clone, Copy, Debug)]
pub struct StagingSlice {
    pub chunk_id: u64,
    pub offset: u64,
    pub gpu_va: u64,
    pub need_barrier: bool,
}

#[derive(Default)]
struct TlsArenaState {
    next_chunk_id: u64,
    base_va: u64,
    used: u64,
    readable: bool,
    retired_chunks: u64,
}

thread_local! {
    static TLS_PROMO_ARENA: RefCell<TlsArenaState> = const {
        RefCell::new(TlsArenaState {
            next_chunk_id: 0,
            base_va: 0,
            used: 0,
            readable: false,
            retired_chunks: 0,
        })
    };
}

/// Zero-mutex per-thread staging allocator for unaligned/oversize promoted CBVs.
pub struct TlsPromoStagingArena;

impl TlsPromoStagingArena {
    #[inline]
    pub fn alloc(reach: u64, alloc_chunk: impl FnOnce(u64) -> Option<u64>) -> Option<StagingSlice> {
        let room = reach.next_multiple_of(PROMO_ALIGN);
        if room > STAGING_CHUNK_BYTES {
            return None;
        }
        TLS_PROMO_ARENA.with_borrow_mut(|arena| {
            if arena.base_va == 0 || arena.used + room > STAGING_CHUNK_BYTES {
                let va = alloc_chunk(STAGING_CHUNK_BYTES)?;
                if arena.base_va != 0 {
                    arena.retired_chunks += 1;
                }
                arena.next_chunk_id += 1;
                arena.base_va = va;
                arena.used = 0;
                arena.readable = false;
            }
            let offset = arena.used;
            arena.used += room;
            let need_barrier = arena.readable;
            arena.readable = true;
            Some(StagingSlice {
                chunk_id: arena.next_chunk_id,
                offset,
                gpu_va: arena.base_va + offset,
                need_barrier,
            })
        })
    }

    pub fn retired_chunks() -> u64 {
        TLS_PROMO_ARENA.with_borrow(|a| a.retired_chunks)
    }

    pub fn reset_for_test() {
        TLS_PROMO_ARENA.with_borrow_mut(|a| *a = TlsArenaState::default());
    }
}

/// Lock-free per-command-list patch record replacing shared `Mutex<V2Patches>`
/// during draw recording; merged at submit under a single epoch check.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct V2PatchEntry {
    pub scratch_va: u64,
    pub word_index: u32,
    pub shift_slot: u32,
    pub seen_epoch: u64,
}

#[derive(Default)]
pub struct ListV2Patches {
    entries: Vec<V2PatchEntry>,
}

impl ListV2Patches {
    #[inline]
    pub fn record(&mut self, scratch_va: u64, word_index: u32, shift_slot: u32, seen_epoch: u64) {
        self.entries.push(V2PatchEntry {
            scratch_va,
            word_index,
            shift_slot,
            seen_epoch,
        });
    }

    /// Merges list patches at submit, returning how many entries needed fix-up
    /// because the shift epoch moved between record and submit.
    pub fn flush_into(
        &mut self,
        current_epoch: u64,
        out: &mut Vec<V2PatchEntry>,
    ) -> usize {
        let mut stale = 0;
        for entry in self.entries.drain(..) {
            if entry.seen_epoch != current_epoch {
                stale += 1;
            }
            out.push(entry);
        }
        stale
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[test]
    fn heap_word_o1_va_and_built_cache_and_tls_arena_work() {
        let card_va = 0x1_0000_0000u64;
        let card_len = 16 << 20;
        let word = 0x8000_0003u32; // units = 3 => offset = 48 => delta = 3, aligned = card_va
        let (va, delta) = resolve_heap_word_va(card_va, card_len, word, 256).unwrap();
        assert_eq!((va, delta), (card_va, 3));
        assert_eq!(
            resolve_heap_word_va(card_va, 64, 0x8000_0004, 64),
            Err(PromotionRefusal::Bounds)
        );

        let mut cache = BuiltPromoCache::default();
        let epoch = PromoEpoch {
            table_gen: 1,
            moved: 2,
            buffers: 3,
            objects: 4,
            writes: 5,
        };
        let mut calls = 0usize;
        for _ in 0..100 {
            let res = cache
                .get_or_resolve(epoch, 0, 7, 1, 256, || {
                    calls += 1;
                    Ok(PromotedBinding {
                        va,
                        delta,
                        staged: false,
                        padded: false,
                    })
                })
                .unwrap();
            assert_eq!(res.va, card_va);
        }
        assert_eq!(calls, 1, "BuiltPromoCache must resolve once per epoch");

        let next_epoch = PromoEpoch { table_gen: 2, ..epoch };
        let _ = cache.get_or_resolve(next_epoch, 0, 7, 1, 256, || {
            calls += 1;
            Ok(PromotedBinding {
                va: card_va + 256,
                delta: 0,
                staged: false,
                padded: false,
            })
        });
        assert_eq!(calls, 2);

        TlsPromoStagingArena::reset_for_test();
        let mut chunks = 0u64;
        let s1 = TlsPromoStagingArena::alloc(256, |_| {
            chunks += 1;
            Some(0x2_0000_0000)
        })
        .unwrap();
        assert!(!s1.need_barrier);
        let s2 = TlsPromoStagingArena::alloc(256, |_| {
            chunks += 1;
            Some(0x3_0000_0000)
        })
        .unwrap();
        assert!(s2.need_barrier);
        assert_eq!(s2.offset, 256);
        assert_eq!(chunks, 1);

        let mut patches = ListV2Patches::default();
        patches.record(0x1000, 3, 9, 10);
        patches.record(0x2000, 4, 10, 11);
        let mut submit_out = Vec::new();
        let stale = patches.flush_into(11, &mut submit_out);
        assert_eq!(stale, 1);
        assert_eq!(submit_out.len(), 2);
    }

    #[test]
    #[ignore = "benchmark"]
    fn promo_prep_12k_draw_8thread_bench() {
        use std::hint::black_box;
        use std::time::Instant;

        const THREADS: usize = 8;
        const DRAWS_PER_THREAD: usize = 1500; // 12,000 draws total per frame
        const ROUNDS: usize = 40;
        const CBVS_PER_DRAW: usize = 4;

        // Baseline: simulated SV2 uncached view/table_constants + global card_promoted mutex + global Mutex<V2Patches>
        let global_arena: Arc<Mutex<(u64, u64)>> = Arc::new(Mutex::new((0x5_0000_0000, 0)));
        let global_patches: Arc<Mutex<Vec<V2PatchEntry>>> = Arc::new(Mutex::new(Vec::new()));
        let fake_table: Vec<u32> = (0..64).map(|i| 0x8000_0000 | (i * 16)).collect();

        let t_base = Instant::now();
        for _ in 0..ROUNDS {
            global_patches.lock().unwrap().clear();
            std::thread::scope(|s| {
                for tid in 0..THREADS {
                    let arena = global_arena.clone();
                    let patches = global_patches.clone();
                    let tbl = &fake_table;
                    s.spawn(move || {
                        let mut sum = 0u64;
                        for d in 0..DRAWS_PER_THREAD {
                            for c in 0..CBVS_PER_DRAW {
                                // Simulate uncached descriptor::view + table_constants hash/lookup (~16 iterations)
                                let mut acc = ((tid * 31 + d * 17 + c) as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
                                for k in 0..16u64 {
                                    acc ^= acc >> 12;
                                    acc = acc.wrapping_mul(0xBF58_476D_1CE4_E5B9).wrapping_add(u64::from(tbl[(d + c + k as usize) % 64]));
                                }
                                // Global mutex staging on 1/8 draws (unaligned/oversize)
                                if d & 7 == 0 {
                                    let mut g = arena.lock().unwrap();
                                    if g.1 + 256 > STAGING_CHUNK_BYTES {
                                        g.0 += STAGING_CHUNK_BYTES;
                                        g.1 = 0;
                                    }
                                    let va = g.0 + g.1;
                                    g.1 += 256;
                                    sum ^= va;
                                }
                                patches.lock().unwrap().push(V2PatchEntry {
                                    scratch_va: acc,
                                    word_index: c as u32,
                                    shift_slot: (d & 63) as u32,
                                    seen_epoch: 1,
                                });
                                sum ^= acc;
                            }
                        }
                        black_box(sum);
                    });
                }
            });
        }
        let base_ms = t_base.elapsed().as_secs_f64() * 1000.0 / ROUNDS as f64;

        // Optimized M1: BuiltPromoCache + SentCbvDedup + TlsPromoStagingArena + ListV2Patches
        let t_opt = Instant::now();
        for round in 0..ROUNDS {
            let submit_patches = Arc::new(Mutex::new(Vec::<V2PatchEntry>::with_capacity(THREADS * DRAWS_PER_THREAD)));
            std::thread::scope(|s| {
                for tid in 0..THREADS {
                    let tbl = &fake_table;
                    let submit_patches = submit_patches.clone();
                    s.spawn(move || {
                        TlsPromoStagingArena::reset_for_test();
                        let mut cache = BuiltPromoCache::default();
                        let mut dedup = SentCbvDedup::default();
                        let mut list_patches = ListV2Patches::default();
                        let epoch = PromoEpoch { table_gen: 1, moved: 1, buffers: 1, objects: 1, writes: 1 };
                        let mut sum = 0u64;
                        let mut chunk_va = 0x6_0000_0000u64 + (tid as u64) * 0x1000_0000;
                        for d in 0..DRAWS_PER_THREAD {
                            let table_slot = (d / 12) as u32;
                            for c in 0..CBVS_PER_DRAW {
                                let binding = cache
                                    .get_or_resolve(epoch, c as u8, table_slot, c as u8, 256, || {
                                        let word = tbl[(d + c) % 64];
                                        let (va, delta) = resolve_heap_word_va(0x1_0000_0000, 16 << 20, word, 256).unwrap();
                                        let staged = if d & 7 == 0 {
                                            TlsPromoStagingArena::alloc(256, |_| {
                                                chunk_va += STAGING_CHUNK_BYTES;
                                                Some(chunk_va)
                                            })
                                            .unwrap()
                                            .gpu_va
                                        } else {
                                            va
                                        };
                                        Ok(PromotedBinding {
                                            va: staged,
                                            delta,
                                            staged: d & 7 == 0,
                                            padded: false,
                                        })
                                    })
                                    .unwrap();
                                if dedup.needs_set(c, binding.va) {
                                    sum ^= binding.va;
                                }
                                list_patches.record(binding.va, c as u32, (d & 63) as u32, 1);
                            }
                        }
                        let mut out = submit_patches.lock().unwrap();
                        list_patches.flush_into(1, &mut out);
                        let _ = round;
                        black_box(sum);
                    });
                }
            });
        }
        let opt_ms = t_opt.elapsed().as_secs_f64() * 1000.0 / ROUNDS as f64;
        println!(
            "PROMO_PREP_12K_BENCH: uncached_global_mutex_ms={base_ms:.3} m1_cached_tls_arena_ms={opt_ms:.3} speedup={:.2}x",
            base_ms / opt_ms
        );
    }
}
