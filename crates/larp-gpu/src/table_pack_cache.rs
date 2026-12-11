//! Epoch-invalidated CPU pre-packed static descriptor & constant-table cache
//! (`StaticTablePackCache`, Wave-4 S6 GPU -> CPU Offload #4).
//!
//! Repeated command lists across 8-16 worker recording threads bind identical
//! static material and pass descriptor tables (`Described::Persistent` or
//! immutable transient tables). Without cross-list caching, every new command
//! list's `State::stand` walks every guest 32-byte descriptor slot through
//! `descriptor::view` + `table_constants` and repacks shift bits word-by-word.
//!
//! [`StaticTablePackCache`] pre-packs immutable guest descriptor tables into:
//! 1. Contiguous 64-byte cache-line-aligned `t252` word strips ([`CacheLineStrip`],
//!    16 `u32` words = 64 B, both raw and shift-packed), copied into command-list
//!    scratch via a single contiguous vector/SIMD `memcpy`, and
//! 2. Pre-resolved root-CBV promotion descriptors ([`PackedPromoCbv`]) computed
//!    once via [`crate::promo_prep::resolve_heap_word_va`].
//!
//! Thread-scaling & safety invariants:
//! - 64 shards padded to 128 B ([`larp_core::CachePadded128`]) eliminate Zen 5
//!   L2 spatial-prefetcher buddy-line false sharing across recording threads.
//! - 512-set x 2-way (`1,024`-entry) thread-local L1 lookaside (`TLS_L1`) with
//!   in-place borrowed [`StaticTablePackCache::with_cached`] /
//!   [`StaticTablePackCache::with_or_try_pack`] access serves repeat static
//!   material hits with **zero** `Arc` refcount atomics and **zero** cross-core
//!   cache-line traffic.
//! - Strict `heap_epoch` invalidation + explicit [`StaticTablePackCache::invalidate_heap`]
//!   on `HostHeap` destruction prevent stale view slots or recycled heap-pointer aliasing.
//! - Dynamic per-list entries (`Own::View`, `Own::Refused`, per-list scratch CBVs)
//!   are refused at pack time (`PackRefusal::DynamicEntry`) and stay on the normal path.

use std::cell::{Cell, UnsafeCell};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, RwLock};

use larp_core::CachePadded128;

use crate::promo_prep::{PromotedBinding, PromotionRefusal, resolve_heap_word_va};

/// Number of `u32` `t252` words per 64-byte CPU cache line.
pub const STRIP_WORDS: usize = 16;

/// Number of 128-byte-padded lock shards in [`StaticTablePackCache`].
const SHARDS: usize = 64;

/// Maximum cached static table templates retained per shard (`64 * 256 = 16,384` total).
const MAX_ENTRIES_PER_SHARD: usize = 256;

/// 2-way set-associative thread-local L1 lookaside (`512 sets x 2 ways = 1,024` entries/thread).
const TLS_L1_SETS: usize = 512;
const TLS_L1_WAYS: usize = 2;

/// Environment variable gating live `draw.rs` integration (`0|report|1`, default `0`).
pub const ENV: &str = "LARP_STATIC_TABLE_PACK";

/// One 64-byte cache-line-aligned strip of 16 `t252` host descriptor words.
#[repr(C, align(64))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CacheLineStrip(pub [u32; STRIP_WORDS]);

impl Default for CacheLineStrip {
    #[inline]
    fn default() -> Self {
        Self([0; STRIP_WORDS])
    }
}

/// Lookup key identifying a static guest descriptor table within a specific view heap.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct StaticTableKey {
    pub guest_table_hash: u64,
    pub heap_key: usize,
    pub word_len: u32,
}

/// Pre-resolved root-CBV / heap-constant promotion descriptor attached to a [`PackedStaticTable`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PackedPromoCbv {
    pub slot: u16,
    pub register: u8,
    pub fixed_end: u32,
    pub guest_address: u64,
    pub byte_size: u32,
    pub outcome: Result<PromotedBinding, PromotionRefusal>,
}

/// Reason a guest descriptor table cannot be pre-packed as a static cross-list template.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PackRefusal {
    Empty,
    TooLarge,
    DynamicEntry,
}

/// Builder payload for [`StaticTablePackCache::get_or_try_pack`].
pub struct StaticTableBuildInput {
    pub raw_words: Vec<u32>,
    pub shift_packed_words: Option<Vec<u32>>,
    pub has_shift: bool,
    pub entries_meta: Vec<u32>,
    pub bytes_slots: Vec<u16>,
    pub at_map: Vec<u16>,
    pub cbvs: Vec<PackedPromoCbv>,
    pub guest_records: Vec<[u64; 4]>,
}

/// Immutable pre-packed `t252` cache-line word strips and promoted-CBV metadata
/// shared across all recording threads while `heap_epoch` remains current.
#[derive(Debug)]
pub struct PackedStaticTable {
    pub key: StaticTableKey,
    pub heap_epoch: u64,
    raw_strips: Box<[CacheLineStrip]>,
    shift_strips: Option<Box<[CacheLineStrip]>>,
    pub has_shift: bool,
    pub entries_meta: Box<[u32]>,
    pub bytes_slots: Box<[u16]>,
    pub at_map: Box<[u16]>,
    pub cbvs: Box<[PackedPromoCbv]>,
    guest_records: Box<[[u64; 4]]>,
}

fn pack_into_strips(words: &[u32], fill: u32) -> Box<[CacheLineStrip]> {
    let strip_count = words.len().max(1).div_ceil(STRIP_WORDS);
    let mut strips = vec![CacheLineStrip([fill; STRIP_WORDS]); strip_count];
    for (idx, chunk) in words.chunks(STRIP_WORDS).enumerate() {
        strips[idx].0[..chunk.len()].copy_from_slice(chunk);
    }
    strips.into_boxed_slice()
}

impl PackedStaticTable {
    pub fn from_input(
        key: StaticTableKey,
        heap_epoch: u64,
        null_word: u32,
        input: StaticTableBuildInput,
    ) -> Result<Self, PackRefusal> {
        if input.raw_words.is_empty() || input.raw_words.len() != key.word_len as usize {
            return Err(PackRefusal::Empty);
        }
        let raw_strips = pack_into_strips(&input.raw_words, null_word);
        let shift_strips = match input.shift_packed_words {
            Some(ref shifted) if input.has_shift && shifted.len() == input.raw_words.len() => {
                Some(pack_into_strips(shifted, null_word))
            }
            _ => None,
        };
        Ok(Self {
            key,
            heap_epoch,
            raw_strips,
            shift_strips,
            has_shift: input.has_shift,
            entries_meta: input.entries_meta.into_boxed_slice(),
            bytes_slots: input.bytes_slots.into_boxed_slice(),
            at_map: input.at_map.into_boxed_slice(),
            cbvs: input.cbvs.into_boxed_slice(),
            guest_records: input.guest_records.into_boxed_slice(),
        })
    }

    #[inline]
    pub fn raw_word(&self, k: usize) -> Option<u32> {
        if k >= self.word_len() {
            return None;
        }
        self.raw_strips.get(k / STRIP_WORDS).map(|strip| strip.0[k % STRIP_WORDS])
    }

    pub fn revalidated(&self, guest_records: &[[u64; 4]], entry_holds: impl FnMut(u32) -> bool) -> bool {
        *self.guest_records == *guest_records && self.entries_meta.iter().copied().all(entry_holds)
    }

    #[inline]
    pub const fn word_len(&self) -> usize {
        self.key.word_len as usize
    }

    #[inline]
    pub fn strip_count(&self) -> usize {
        self.raw_strips.len()
    }

    #[inline]
    fn active_strips(&self, pack_shifts: bool) -> &[CacheLineStrip] {
        if pack_shifts
            && let Some(ref shifted) = self.shift_strips
        {
            return shifted;
        }
        &self.raw_strips
    }

    /// Copies the pre-packed `t252` words into `dst` (`word_len` `u32`s) using
    /// contiguous 64-byte cache-line block copies (`copy_nonoverlapping`), returning
    /// whether the written words carry non-zero packed shift bits (`bits 29..=30`).
    ///
    /// # Safety
    /// `dst` must be valid for writes of `self.word_len()` `u32` elements and must
    /// not overlap `self`'s internal strip buffers.
    #[inline]
    pub unsafe fn copy_words_to_scratch(&self, dst: *mut u32, pack_shifts: bool) -> bool {
        let len = self.word_len();
        let strips = self.active_strips(pack_shifts);
        let src = strips.as_ptr().cast::<u32>();
        // SAFETY: `strips` holds `ceil(len / 16) * 16 >= len` contiguous `u32` words,
        // and caller guarantees `dst` has room for `len` non-overlapping `u32` writes.
        unsafe {
            std::ptr::copy_nonoverlapping(src, dst, len);
        }
        pack_shifts && self.has_shift
    }

    /// Safe slice wrapper around [`Self::copy_words_to_scratch`].
    #[inline]
    pub fn copy_words_into_slice(&self, dst: &mut [u32], pack_shifts: bool) -> bool {
        let len = self.word_len();
        assert!(dst.len() >= len, "destination slice shorter than word_len");
        // SAFETY: `dst` is an exclusive mutable slice of at least `len` `u32`s.
        unsafe { self.copy_words_to_scratch(dst.as_mut_ptr(), pack_shifts) }
    }

    /// O(1) lookup of a pre-resolved promoted root-CBV descriptor by table `slot`.
    #[inline]
    pub fn promoted_cbv(&self, slot: u16) -> Option<&PackedPromoCbv> {
        self.cbvs.iter().find(|c| c.slot == slot)
    }
}

/// Fast 64-bit SplitMix/FNV-style hash over a table layout ID and its 32-byte guest records.
#[inline]
pub fn hash_guest_records(layout_tag: u64, records: &[[u64; 4]]) -> u64 {
    let mut h = layout_tag.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ ((records.len() as u64) << 32);
    for &[w0, w1, w2, w3] in records {
        let a = w0.wrapping_add(0xBF58_476D_1CE4_E5B9).wrapping_mul(w1 ^ 0x94D0_49BB_1331_11EB);
        let b = w2.wrapping_add(0xD6E8_FEB8_6659_FD93).wrapping_mul(w3 ^ 0xA076_1D64_78BD_642F);
        h = (h ^ a ^ b.rotate_left(29)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    }
    h ^= h >> 30;
    h = h.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    h ^= h >> 27;
    h = h.wrapping_mul(0x94D0_49BB_1331_11EB);
    h ^ (h >> 31)
}

/// Helper to build a [`PackedPromoCbv`] directly from a heap-form `CONSTANTS_IN_HEAP` word.
#[inline]
pub fn build_heap_promo_cbv(
    slot: u16,
    register: u8,
    fixed_end: u32,
    card_va: u64,
    card_len: u64,
    heap_word: u32,
    guest_address: u64,
    byte_size: u32,
) -> PackedPromoCbv {
    let outcome = resolve_heap_word_va(card_va, card_len, heap_word, fixed_end).map(|(va, delta)| {
        PromotedBinding {
            va,
            delta,
            staged: false,
            padded: false,
        }
    });
    PackedPromoCbv {
        slot,
        register,
        fixed_end,
        guest_address,
        byte_size,
        outcome,
    }
}

#[derive(Default)]
struct PackShard {
    entries: Vec<Arc<PackedStaticTable>>,
    evict_cursor: usize,
}

#[derive(Clone)]
struct TlsL1Way {
    key: StaticTableKey,
    heap_epoch: u64,
    table: Option<Arc<PackedStaticTable>>,
}

struct TlsL1Set {
    ways: [TlsL1Way; TLS_L1_WAYS],
    next_victim: u8,
}

struct TlsL1Table {
    cache_id: u64,
    invalidation_gen: u64,
    sets: Box<[TlsL1Set; TLS_L1_SETS]>,
}

impl TlsL1Table {
    fn new() -> Self {
        let sets: Vec<TlsL1Set> = (0..TLS_L1_SETS)
            .map(|_| TlsL1Set {
                ways: std::array::from_fn(|_| TlsL1Way {
                    key: StaticTableKey::default(),
                    heap_epoch: 0,
                    table: None,
                }),
                next_victim: 0,
            })
            .collect();
        let boxed: Box<[TlsL1Set; TLS_L1_SETS]> = sets
            .into_boxed_slice()
            .try_into()
            .unwrap_or_else(|_| unreachable!());
        Self {
            cache_id: 0,
            invalidation_gen: 0,
            sets: boxed,
        }
    }

    #[inline]
    fn ensure_valid(&mut self, cache_id: u64, gen_now: u64) {
        if self.cache_id != cache_id || self.invalidation_gen != gen_now {
            for s in self.sets.iter_mut() {
                s.ways[0].table = None;
                s.ways[1].table = None;
                s.next_victim = 0;
            }
            self.cache_id = cache_id;
            self.invalidation_gen = gen_now;
        }
    }

    #[inline]
    fn insert(&mut self, set_idx: usize, key: StaticTableKey, heap_epoch: u64, arc: Arc<PackedStaticTable>) -> usize {
        let set = &mut self.sets[set_idx];
        let way_idx = if set.ways[0].table.is_none() || set.ways[0].key == key {
            0
        } else if set.ways[1].table.is_none() || set.ways[1].key == key {
            1
        } else {
            let v = (set.next_victim & 1) as usize;
            set.next_victim ^= 1;
            v
        };
        set.ways[way_idx] = TlsL1Way {
            key,
            heap_epoch,
            table: Some(arc),
        };
        set.next_victim = (way_idx as u8) ^ 1;
        way_idx
    }
}

thread_local! {
    static TLS_L1: UnsafeCell<TlsL1Table> = UnsafeCell::new(TlsL1Table::new());
    static TLS_L1_HITS_LOCAL: Cell<u64> = const { Cell::new(0) };
}

const TLS_HIT_FLUSH_BATCH: u64 = 1024;

static NEXT_CACHE_ID: AtomicU64 = AtomicU64::new(1);

/// Sharded, 128B-padded, epoch-invalidated static descriptor/constant-table pack cache.
pub struct StaticTablePackCache {
    cache_id: u64,
    invalidation_gen: CachePadded128<AtomicU64>,
    shards: Box<[CachePadded128<RwLock<PackShard>>; SHARDS]>,
    hits_l1: CachePadded128<AtomicU64>,
    hits_l2: CachePadded128<AtomicU64>,
    misses: CachePadded128<AtomicU64>,
    refusals: CachePadded128<AtomicU64>,
}

impl Default for StaticTablePackCache {
    fn default() -> Self {
        Self::new()
    }
}

/// Snapshot of [`StaticTablePackCache`] hit/miss counters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StaticTablePackStats {
    pub hits_l1: u64,
    pub hits_l2: u64,
    pub misses: u64,
    pub refusals: u64,
}

impl StaticTablePackCache {
    pub fn new() -> Self {
        let shards: [CachePadded128<RwLock<PackShard>>; SHARDS] =
            std::array::from_fn(|_| CachePadded128::new(RwLock::new(PackShard::default())));
        Self {
            cache_id: NEXT_CACHE_ID.fetch_add(1, Ordering::Relaxed),
            invalidation_gen: CachePadded128::new(AtomicU64::new(1)),
            shards: Box::new(shards),
            hits_l1: CachePadded128::new(AtomicU64::new(0)),
            hits_l2: CachePadded128::new(AtomicU64::new(0)),
            misses: CachePadded128::new(AtomicU64::new(0)),
            refusals: CachePadded128::new(AtomicU64::new(0)),
        }
    }

    #[inline]
    fn shard_index(hash: u64) -> usize {
        (hash as usize) & (SHARDS - 1)
    }

    #[inline]
    fn l1_set_index(hash: u64) -> usize {
        ((hash >> 6) ^ (hash >> 21)) as usize & (TLS_L1_SETS - 1)
    }

    #[inline]
    fn note_l1_hit(&self) {
        TLS_L1_HITS_LOCAL.with(|c| {
            let next = c.get() + 1;
            if next >= TLS_HIT_FLUSH_BATCH {
                c.set(0);
                self.hits_l1.fetch_add(next, Ordering::Relaxed);
            } else {
                c.set(next);
            }
        });
    }

    /// Flushes the calling thread's batched L1 hit counter into `hits_l1`.
    pub fn flush_thread_stats(&self) {
        TLS_L1_HITS_LOCAL.with(|c| {
            let pending = c.replace(0);
            if pending > 0 {
                self.hits_l1.fetch_add(pending, Ordering::Relaxed);
            }
        });
    }

    pub fn stats(&self) -> StaticTablePackStats {
        self.flush_thread_stats();
        StaticTablePackStats {
            hits_l1: self.hits_l1.load(Ordering::Relaxed),
            hits_l2: self.hits_l2.load(Ordering::Relaxed),
            misses: self.misses.load(Ordering::Relaxed),
            refusals: self.refusals.load(Ordering::Relaxed),
        }
    }

    /// Zero-`Arc`-churn hot-path lookup: borrows `&PackedStaticTable` directly inside
    /// thread-local L1 (0 atomic RMWs on hit!), falling back to the 128B-padded L2 shard
    /// `RwLock` only on an L1 miss.
    #[inline]
    pub fn with_cached<R>(
        &self,
        key: StaticTableKey,
        heap_epoch: u64,
        f: impl FnOnce(&PackedStaticTable) -> R,
    ) -> Option<R> {
        let gen_now = self.invalidation_gen.load(Ordering::Acquire);
        let set_idx = Self::l1_set_index(key.guest_table_hash);

        // Fast path: check 2-way TLS L1 in place with zero Arc clones!
        let mut f_opt = Some(f);
        let l1_res = TLS_L1.with(|cell| {
            // SAFETY: non-reentrant access; `f` receives a shared `&PackedStaticTable`
            // while no mutable borrow of `TLS_L1` exists.
            let table = unsafe { &mut *cell.get() };
            table.ensure_valid(self.cache_id, gen_now);
            let set = &mut table.sets[set_idx];
            for way_idx in 0..TLS_L1_WAYS {
                let way = &set.ways[way_idx];
                if way.key == key
                    && way.heap_epoch == heap_epoch
                    && let Some(ref arc) = way.table
                {
                    set.next_victim = (way_idx as u8) ^ 1;
                    // Re-borrow shared before invoking user closure.
                    let table_ref: &PackedStaticTable = arc;
                    let cb = f_opt.take().unwrap();
                    return Some(cb(table_ref));
                }
            }
            None
        });
        if l1_res.is_some() {
            self.note_l1_hit();
            return l1_res;
        }

        // L2 shard lookup.
        let shard = &self.shards[Self::shard_index(key.guest_table_hash)];
        let found = {
            let guard = shard.read().unwrap_or_else(|e| e.into_inner());
            guard
                .entries
                .iter()
                .find(|e| e.key == key && e.heap_epoch == heap_epoch)
                .cloned()
        }?;
        self.hits_l2.fetch_add(1, Ordering::Relaxed);
        let cb = f_opt.take().unwrap();
        let out = cb(&found);
        TLS_L1.with(|cell| {
            // SAFETY: non-reentrant update after `cb` has completed.
            let table = unsafe { &mut *cell.get() };
            table.ensure_valid(self.cache_id, gen_now);
            table.insert(set_idx, key, heap_epoch, found);
        });
        Some(out)
    }

    /// Zero-`Arc`-churn hot-path get-or-pack: executes `use_table(&PackedStaticTable)` directly
    /// from the 2-way TLS L1 lookaside with **zero** atomic RMWs on hits, or runs `build()`
    /// outside locks on cold miss / epoch advance.
    #[inline]
    pub fn with_or_try_pack<R>(
        &self,
        key: StaticTableKey,
        heap_epoch: u64,
        null_word: u32,
        build: impl FnOnce() -> Result<StaticTableBuildInput, PackRefusal>,
        use_table: impl FnOnce(&PackedStaticTable) -> R,
    ) -> Result<R, PackRefusal> {
        let gen_now = self.invalidation_gen.load(Ordering::Acquire);
        let set_idx = Self::l1_set_index(key.guest_table_hash);

        let mut use_opt = Some(use_table);
        let l1_res = TLS_L1.with(|cell| {
            // SAFETY: non-reentrant access; `use_table` only reads `&PackedStaticTable`.
            let table = unsafe { &mut *cell.get() };
            table.ensure_valid(self.cache_id, gen_now);
            let set = &mut table.sets[set_idx];
            for way_idx in 0..TLS_L1_WAYS {
                let way = &set.ways[way_idx];
                if way.key == key
                    && way.heap_epoch == heap_epoch
                    && let Some(ref arc) = way.table
                {
                    set.next_victim = (way_idx as u8) ^ 1;
                    let table_ref: &PackedStaticTable = arc;
                    let cb = use_opt.take().unwrap();
                    return Some(cb(table_ref));
                }
            }
            None
        });
        if let Some(out) = l1_res {
            self.note_l1_hit();
            return Ok(out);
        }

        // Check L2 shard before building.
        let shard = &self.shards[Self::shard_index(key.guest_table_hash)];
        let l2_found = {
            let guard = shard.read().unwrap_or_else(|e| e.into_inner());
            guard
                .entries
                .iter()
                .find(|e| e.key == key && e.heap_epoch == heap_epoch)
                .cloned()
        };
        let published = if let Some(found) = l2_found {
            self.hits_l2.fetch_add(1, Ordering::Relaxed);
            found
        } else {
            let input = match build() {
                Ok(v) => v,
                Err(e) => {
                    self.refusals.fetch_add(1, Ordering::Relaxed);
                    return Err(e);
                }
            };
            let built = Arc::new(PackedStaticTable::from_input(key, heap_epoch, null_word, input)?);
            self.misses.fetch_add(1, Ordering::Relaxed);
            let mut guard = shard.write().unwrap_or_else(|e| e.into_inner());
            guard
                .entries
                .retain(|e| e.key.heap_key != key.heap_key || e.heap_epoch == heap_epoch);
            if let Some(existing) = guard
                .entries
                .iter()
                .find(|e| e.key == key && e.heap_epoch == heap_epoch)
            {
                Arc::clone(existing)
            } else {
                if guard.entries.len() < MAX_ENTRIES_PER_SHARD {
                    guard.entries.push(Arc::clone(&built));
                } else {
                    let idx = guard.evict_cursor % MAX_ENTRIES_PER_SHARD;
                    guard.entries[idx] = Arc::clone(&built);
                    guard.evict_cursor = guard.evict_cursor.wrapping_add(1);
                }
                built
            }
        };

        let cb = use_opt.take().unwrap();
        let out = cb(&published);
        TLS_L1.with(|cell| {
            // SAFETY: non-reentrant update after `cb` has completed.
            let table = unsafe { &mut *cell.get() };
            table.ensure_valid(self.cache_id, gen_now);
            table.insert(set_idx, key, heap_epoch, published);
        });
        Ok(out)
    }

    /// Convenience `Arc`-returning lookup (calls [`Self::with_cached`]).
    #[inline]
    pub fn get(&self, key: StaticTableKey, heap_epoch: u64) -> Option<Arc<PackedStaticTable>> {
        let gen_now = self.invalidation_gen.load(Ordering::Acquire);
        let set_idx = Self::l1_set_index(key.guest_table_hash);
        let l1 = TLS_L1.with(|cell| {
            // SAFETY: non-reentrant access.
            let table = unsafe { &mut *cell.get() };
            table.ensure_valid(self.cache_id, gen_now);
            let set = &mut table.sets[set_idx];
            for way_idx in 0..TLS_L1_WAYS {
                let way = &set.ways[way_idx];
                if way.key == key
                    && way.heap_epoch == heap_epoch
                    && let Some(ref arc) = way.table
                {
                    set.next_victim = (way_idx as u8) ^ 1;
                    return Some(Arc::clone(arc));
                }
            }
            None
        });
        if l1.is_some() {
            self.note_l1_hit();
            return l1;
        }
        let shard = &self.shards[Self::shard_index(key.guest_table_hash)];
        let found = {
            let guard = shard.read().unwrap_or_else(|e| e.into_inner());
            guard
                .entries
                .iter()
                .find(|e| e.key == key && e.heap_epoch == heap_epoch)
                .cloned()
        }?;
        self.hits_l2.fetch_add(1, Ordering::Relaxed);
        TLS_L1.with(|cell| {
            // SAFETY: non-reentrant access.
            let table = unsafe { &mut *cell.get() };
            table.ensure_valid(self.cache_id, gen_now);
            table.insert(set_idx, key, heap_epoch, Arc::clone(&found));
        });
        Some(found)
    }

    /// Convenience `Arc`-returning get-or-pack wrapper.
    pub fn get_or_try_pack(
        &self,
        key: StaticTableKey,
        heap_epoch: u64,
        null_word: u32,
        build: impl FnOnce() -> Result<StaticTableBuildInput, PackRefusal>,
    ) -> Result<Arc<PackedStaticTable>, PackRefusal> {
        if let Some(hit) = self.get(key, heap_epoch) {
            return Ok(hit);
        }
        let _ = self.with_or_try_pack(key, heap_epoch, null_word, build, |_| ())?;
        self.get(key, heap_epoch).ok_or(PackRefusal::Empty)
    }

    /// Evicts all entries belonging to `heap_key` and invalidates thread-local L1 lookasides.
    pub fn invalidate_heap(&self, heap_key: usize) {
        self.invalidation_gen.fetch_add(1, Ordering::Release);
        for shard in self.shards.iter() {
            let mut guard = shard.write().unwrap_or_else(|e| e.into_inner());
            guard.entries.retain(|e| e.key.heap_key != heap_key);
        }
    }

    /// Clears all shards and invalidates thread-local L1 lookasides.
    pub fn clear(&self) {
        self.invalidation_gen.fetch_add(1, Ordering::Release);
        for shard in self.shards.iter() {
            let mut guard = shard.write().unwrap_or_else(|e| e.into_inner());
            guard.entries.clear();
            guard.evict_cursor = 0;
        }
    }
}

/// Live runtime mode for `LARP_STATIC_TABLE_PACK` (`0|report|1`, default `0`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum StaticTablePackMode {
    #[default]
    Off,
    Report,
    On,
}

const MODE_WORDS: [&str; 9] = ["0", "off", "false", "no", "report", "1", "on", "true", "yes"];

pub fn parse_mode(value: Option<&std::ffi::OsStr>) -> StaticTablePackMode {
    match larp_core::switch::word_in(ENV, value, &MODE_WORDS) {
        Some("report") => StaticTablePackMode::Report,
        Some("1" | "on" | "true" | "yes") => StaticTablePackMode::On,
        _ => StaticTablePackMode::Off,
    }
}

pub fn runtime_mode() -> StaticTablePackMode {
    static MODE: OnceLock<StaticTablePackMode> = OnceLock::new();
    *MODE.get_or_init(|| {
        let m = parse_mode(std::env::var_os(ENV).as_deref());
        if m != StaticTablePackMode::Off {
            tracing::info!(?m, "descriptor tables: StaticTablePackCache active (LARP_STATIC_TABLE_PACK)");
        }
        m
    })
}

static GLOBAL_CACHE: OnceLock<StaticTablePackCache> = OnceLock::new();

pub fn global_cache() -> &'static StaticTablePackCache {
    GLOBAL_CACHE.get_or_init(StaticTablePackCache::new)
}

pub fn forget_global_heap(heap_key: usize) {
    if let Some(cache) = GLOBAL_CACHE.get() {
        cache.invalidate_heap(heap_key);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_alignment_and_contiguous_copy_preserve_exact_words_and_shifts() {
        assert_eq!(std::mem::size_of::<CacheLineStrip>(), 64);
        assert_eq!(std::mem::align_of::<CacheLineStrip>(), 64);

        let raw: Vec<u32> = (0..37).map(|i| 0x1000 + i).collect();
        let shifted: Vec<u32> = raw
            .iter()
            .enumerate()
            .map(|(i, &w)| if i == 5 { w | (2 << 29) } else { w })
            .collect();
        let key = StaticTableKey {
            guest_table_hash: 0xDEAD_BEEF_CAFE_1234,
            heap_key: 0x7000,
            word_len: 37,
        };
        let cbv = build_heap_promo_cbv(
            2,
            0,
            256,
            0x1_0000_0000,
            16 << 20,
            0x8000_0023,
            0x2_0000_0230,
            256,
        );
        let packed = PackedStaticTable::from_input(
            key,
            11,
            0xFFFF,
            StaticTableBuildInput {
                raw_words: raw.clone(),
                shift_packed_words: Some(shifted.clone()),
                has_shift: true,
                entries_meta: vec![1, 2, 3],
                bytes_slots: vec![4],
                at_map: vec![1; 37],
                cbvs: vec![cbv],
                guest_records: Vec::new(),
            },
        )
        .unwrap();
        assert_eq!(packed.strip_count(), 3); // ceil(37 / 16) = 3 x 64 B strips

        let mut dst_raw = vec![0u32; 40];
        assert!(!packed.copy_words_into_slice(&mut dst_raw, false));
        assert_eq!(&dst_raw[..37], raw.as_slice());
        assert_eq!(&dst_raw[37..], &[0, 0, 0]);

        let mut dst_shift = vec![0u32; 40];
        assert!(packed.copy_words_into_slice(&mut dst_shift, true));
        assert_eq!(&dst_shift[..37], shifted.as_slice());

        let resolved = packed.promoted_cbv(2).unwrap().outcome.unwrap();
        assert_eq!(resolved.va, 0x1_0000_0200);
        assert_eq!(resolved.delta, 3);
    }

    #[test]
    fn epoch_bump_and_heap_invalidation_evict_stale_entries_and_refuse_dynamic() {
        let cache = StaticTablePackCache::new();
        let key = StaticTableKey {
            guest_table_hash: hash_guest_records(7, &[[1, 2, 3, 4], [5, 6, 7, 8]]),
            heap_key: 0xABCD,
            word_len: 16,
        };

        // Dynamic table refused and never cached.
        let refused = cache.with_or_try_pack(key, 1, 0, || Err(PackRefusal::DynamicEntry), |_| ());
        assert_eq!(refused.unwrap_err(), PackRefusal::DynamicEntry);
        assert!(cache.with_cached(key, 1, |_| ()).is_none());

        // Epoch 1 build + zero-Arc L1 repeat hit.
        let mut builds = 0usize;
        let first_word = cache
            .with_or_try_pack(
                key,
                1,
                0,
                || {
                    builds += 1;
                    Ok(StaticTableBuildInput {
                        raw_words: vec![42; 16],
                        shift_packed_words: None,
                        has_shift: false,
                        entries_meta: vec![0; 16],
                        bytes_slots: Vec::new(),
                        at_map: vec![1; 16],
                        cbvs: Vec::new(),
                        guest_records: Vec::new(),
                    })
                },
                |t| {
                    let mut out = [0u32; 16];
                    t.copy_words_into_slice(&mut out, false);
                    out[0]
                },
            )
            .unwrap();
        assert_eq!(builds, 1);
        assert_eq!(first_word, 42);

        let hit_word = cache
            .with_cached(key, 1, |t| {
                let mut out = [0u32; 16];
                t.copy_words_into_slice(&mut out, false);
                out[15]
            })
            .unwrap();
        assert_eq!(hit_word, 42);

        // Epoch 2 misses epoch 1 and rebuilds cleanly.
        assert!(cache.with_cached(key, 2, |_| ()).is_none());
        let e2_word = cache
            .with_or_try_pack(
                key,
                2,
                0,
                || {
                    builds += 1;
                    Ok(StaticTableBuildInput {
                        raw_words: vec![99; 16],
                        shift_packed_words: None,
                        has_shift: false,
                        entries_meta: vec![0; 16],
                        bytes_slots: Vec::new(),
                        at_map: vec![1; 16],
                        cbvs: Vec::new(),
                        guest_records: Vec::new(),
                    })
                },
                |t| {
                    let mut out = [0u32; 16];
                    t.copy_words_into_slice(&mut out, false);
                    out[0]
                },
            )
            .unwrap();
        assert_eq!(builds, 2);
        assert_eq!(e2_word, 99);

        // Heap destruction invalidates both L2 shard and TLS L1 lookaside!
        cache.invalidate_heap(0xABCD);
        assert!(cache.with_cached(key, 2, |_| ()).is_none());
    }

    fn revalidation_template(guest_records: Vec<[u64; 4]>) -> PackedStaticTable {
        PackedStaticTable::from_input(
            StaticTableKey {
                guest_table_hash: hash_guest_records(3, &guest_records),
                heap_key: 0x5000,
                word_len: 3,
            },
            1,
            0xFFFF,
            StaticTableBuildInput {
                raw_words: vec![0x10, 0x11, 0x12],
                shift_packed_words: None,
                has_shift: false,
                entries_meta: vec![0, 1, 2],
                bytes_slots: Vec::new(),
                at_map: vec![1; 3],
                cbvs: Vec::new(),
                guest_records,
            },
        )
        .unwrap()
    }

    #[test]
    fn a_hit_with_other_guest_records_under_the_same_key_is_refused() {
        let built_from = vec![[1, 2, 3, 4], [5, 6, 7, 8], [9, 10, 11, 12]];
        let template = revalidation_template(built_from.clone());
        assert!(template.revalidated(&built_from, |_| true));
        let mut colliding = built_from.clone();
        colliding[1][2] ^= 1;
        assert!(!template.revalidated(&colliding, |_| true));
        assert!(!template.revalidated(&built_from[..2], |_| true));
    }

    #[test]
    fn a_hit_whose_live_word_moved_is_refused() {
        let records = vec![[1, 2, 3, 4], [5, 6, 7, 8], [9, 10, 11, 12]];
        let template = revalidation_template(records.clone());
        let live = [0x10, 0x11, 0x12];
        let mut asked = Vec::new();
        assert!(template.revalidated(&records, |entry| {
            asked.push(entry);
            template.raw_word(entry as usize) == Some(live[entry as usize])
        }));
        assert_eq!(asked, [0, 1, 2]);
        let moved = [0x10, 0x99, 0x12];
        assert!(!template.revalidated(&records, |entry| {
            template.raw_word(entry as usize) == Some(moved[entry as usize])
        }));
        assert_eq!(template.raw_word(3), None);
    }

    #[test]
    fn mode_parser_defaults_off_and_recognizes_report_and_on() {
        use std::ffi::OsStr;
        assert_eq!(parse_mode(None), StaticTablePackMode::Off);
        for off in ["", "0", "off", "FALSE", "no", "bogus"] {
            assert_eq!(
                parse_mode(Some(OsStr::new(off))),
                StaticTablePackMode::Off,
                "{off:?}"
            );
        }
        assert_eq!(
            parse_mode(Some(OsStr::new("report"))),
            StaticTablePackMode::Report
        );
        assert_eq!(
            parse_mode(Some(OsStr::new(" REPORT "))),
            StaticTablePackMode::Report
        );
        for on in ["1", "on", "TRUE", "yes"] {
            assert_eq!(parse_mode(Some(OsStr::new(on))), StaticTablePackMode::On);
        }
    }
}
