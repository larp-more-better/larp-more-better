//! Short-lived working set for ordinary zlib requests. Changing the camera can
//! repeatedly request the same compressed blocks, even when the file data is
//! already in the OS cache. BCPack uses the separate persistent store.
use super::{MEMORY_SOURCE, Request, ZLIB};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};

const SHARDS: usize = 16;
const MIB: usize = 1 << 20;
const MAX_ENTRIES: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Source {
    File {
        generation: u64,
        offset: u64,
        bytes: u32,
    },
    Memory([u8; 32]),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Key {
    source: Source,
    size: u32,
}

#[derive(Default)]
struct Shard {
    used: usize,
    order: VecDeque<Key>,
    data: super::store::FastMap<Key, (Arc<Vec<u8>>, bool)>,
    files: super::store::FastMap<u64, usize>,
}

impl Key {
    fn generation(&self) -> Option<u64> {
        match self.source {
            Source::File { generation, .. } => Some(generation),
            Source::Memory(_) => None,
        }
    }
}

impl Shard {
    fn get(&mut self, key: &Key) -> Option<Arc<Vec<u8>>> {
        let (value, used) = self.data.get_mut(key)?;
        *used = true;
        Some(value.clone())
    }

    // Second chance for frequently zoomed assets. A scan of unrelated world
    // data should evict cold entries first. One order entry per live key.
    // Returns evicted entries so the caller can drop multi-MiB buffers outside the shard lock.
    fn insert(&mut self, key: Key, value: Arc<Vec<u8>>, budget: usize) -> Vec<Arc<Vec<u8>>> {
        let mut evicted = Vec::new();
        let cost = value.capacity();
        if cost > budget || self.data.contains_key(&key) {
            return evicted;
        }
        while self.used + cost > budget || self.order.len() >= MAX_ENTRIES {
            let Some(old) = self.order.pop_front() else {
                return evicted;
            };
            if let Some((_, referenced)) = self.data.get_mut(&old)
                && std::mem::take(referenced)
            {
                self.order.push_back(old);
                continue;
            }
            if let Some(dead) = self.remove(&old) {
                evicted.push(dead);
            }
        }
        self.order.push_back(key);
        self.used += cost;
        if let Some(generation) = key.generation() {
            *self.files.entry(generation).or_default() += 1;
        }
        self.data.insert(key, (value, false));
        evicted
    }

    fn remove(&mut self, key: &Key) -> Option<Arc<Vec<u8>>> {
        let (value, _) = self.data.remove(key)?;
        self.used -= value.capacity();
        if let Some(generation) = key.generation()
            && let std::collections::hash_map::Entry::Occupied(mut live) = self.files.entry(generation)
        {
            *live.get_mut() -= 1;
            if *live.get() == 0 {
                live.remove();
            }
        }
        Some(value)
    }

    fn purge_generation(&mut self, generation: u64) -> Vec<Arc<Vec<u8>>> {
        if !self.files.contains_key(&generation) {
            return Vec::new();
        }
        let dead: Vec<Key> = self.order.iter().filter(|key| key.generation() == Some(generation)).copied().collect();
        self.order.retain(|key| key.generation() != Some(generation));
        dead.iter().filter_map(|key| self.remove(key)).collect()
    }
}

fn budget_mb(ram_mib: Option<u64>) -> usize {
    match ram_mib {
        Some(49_152..) => 768,
        Some(32_769..) => 512,
        // Auto leaves the budget to the engine on 16 GiB PCs. Allow for
        // hardware-reserved RAM in the amount Windows reports.
        Some(15_360..) => 192,
        _ => 0,
    }
}

fn budget() -> usize {
    static BYTES: OnceLock<usize> = OnceLock::new();
    *BYTES.get_or_init(|| {
        let mb = std::env::var("LARP_INFLATE_CACHE_MB")
            .ok()
            .and_then(|s| s.trim().parse::<usize>().ok())
            .unwrap_or_else(|| budget_mb(super::total_ram_mib()))
            .min(2048);
        tracing::info!(mb, "dstorage: decoded zlib working set");
        mb * MIB / SHARDS
    })
}

static CACHE: OnceLock<[Mutex<Shard>; SHARDS]> = OnceLock::new();

fn shard(key: &Key) -> &'static Mutex<Shard> {
    let shards = CACHE.get_or_init(|| std::array::from_fn(|_| Mutex::default()));
    let seed = match key.source {
        Source::File {
            generation, offset, ..
        } => offset ^ generation.wrapping_mul(0x9e3779b97f4a7c15),
        Source::Memory(bytes) => u64::from_le_bytes(bytes[..8].try_into().unwrap()),
    };
    &shards[(seed.wrapping_mul(0x9e3779b97f4a7c15) >> 60) as usize]
}

fn count(hit: bool, size: usize, memory: bool) {
    static REPORT: OnceLock<bool> = OnceLock::new();
    if !*REPORT.get_or_init(|| std::env::var("LARP_INFLATE_STATS").as_deref() == Ok("1")) {
        return;
    }
    static REQUESTS: AtomicU64 = AtomicU64::new(0);
    static MEMORY: AtomicU64 = AtomicU64::new(0);
    static HITS: AtomicU64 = AtomicU64::new(0);
    static BYTES: AtomicU64 = AtomicU64::new(0);
    if hit {
        HITS.fetch_add(1, Relaxed);
        BYTES.fetch_add(size as u64, Relaxed);
    }
    if memory {
        MEMORY.fetch_add(1, Relaxed);
    }
    let requests = REQUESTS.fetch_add(1, Relaxed) + 1;
    if requests % 1024 == 0 {
        tracing::info!(
            requests,
            memory = MEMORY.load(Relaxed),
            hits = HITS.load(Relaxed),
            reused_mb = BYTES.load(Relaxed) >> 20,
            "dstorage: zlib reuse"
        );
    }
}

/// File reads are stable for the life of the open, read-only, FILE_SHARE_READ
/// handle. A new open always receives a fresh generation, even at the same
/// path and object address. Memory sources can be overwritten between reads.
pub(super) fn serve(request: &Request) -> Option<Arc<Vec<u8>>> {
    serve_with_limit(request, budget())
}

pub(super) fn purge_generation(generation: u64) -> usize {
    let Some(shards) = CACHE.get() else {
        return 0;
    };
    shards
        .iter()
        .map(|shard| {
            let dead = shard.lock().unwrap_or_else(|e| e.into_inner()).purge_generation(generation);
            dead.iter().map(|value| value.capacity()).sum::<usize>()
        })
        .sum()
}

fn serve_with_limit(request: &Request, limit: usize) -> Option<Arc<Vec<u8>>> {
    if request.options != ZLIB && request.options != (ZLIB | MEMORY_SOURCE) {
        return None;
    }
    let size = request.destination_size;
    if !(4096..=4 * 1024 * 1024).contains(&size)
        || size as usize > limit
        || request.source_size == 0
        || request.source.is_null()
    {
        return None;
    }
    let memory = request.options & MEMORY_SOURCE != 0;
    let source = if memory {
        // SAFETY: request validation and lifetime are the same as `read_source`.
        let bytes = unsafe {
            std::slice::from_raw_parts(request.source.cast::<u8>(), request.source_size as usize)
        };
        Source::Memory(*blake3::hash(bytes).as_bytes())
    } else {
        // SAFETY: file reference is held by this worker until completion.
        let file = unsafe { &*request.source.cast::<super::Instance<super::File>>() };
        Source::File {
            generation: file.state.generation,
            offset: request.offset,
            bytes: request.source_size,
        }
    };
    let key = Key { source, size };
    let bucket = shard(&key);
    let hit = bucket.lock().unwrap_or_else(|e| e.into_inner()).get(&key);
    count(hit.is_some(), size as usize, memory);
    if let Some(data) = hit {
        return Some(data);
    }
    // No lock held during I/O, decoding or copying to the title. Cache only
    // successful results, and never remember uninitialised destination tails.
    // On any read or zlib decode failure, return `None` without calling `fail`
    // so `dstorage::execute` falls through cleanly to `unpack` + `retry_archive`
    // (including the 64 KiB `.rpf` 4-byte tail recovery path).
    let compressed = super::unpacked_source(request, 0).ok()?;
    let mut data = super::inflate_vec(&compressed, size as usize).ok()?;
    // Shrink oversized allocations (>25% slack) so short inflates don't pin
    // up to 4 MiB of RAM and cache budget.
    if data.len().saturating_mul(4) <= data.capacity().saturating_mul(3) {
        data.shrink_to_fit();
    }

    let decoded = Arc::new(data);
    let evicted = bucket
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(key, decoded.clone(), limit);
    drop(evicted);
    Some(decoded)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn key(i: u64) -> Key {
        Key {
            source: Source::File {
                generation: i,
                offset: 0,
                bytes: 4,
            },
            size: 8,
        }
    }
    #[test]
    fn clock_keeps_hot_entries_and_active_copies_survive_eviction() {
        let mut cache = Shard::default();
        for i in 0..2 {
            cache.insert(key(i), Arc::new(vec![i as u8; 8]), 16);
        }
        let hold = cache.get(&key(0)).unwrap();
        cache.insert(key(2), Arc::new(vec![2; 8]), 16);
        assert!(cache.get(&key(1)).is_none());
        assert!(cache.get(&key(0)).is_some());
        for i in 3..9 {
            cache.insert(key(i), Arc::new(vec![i as u8; 8]), 16);
        }
        assert_eq!(hold.as_slice(), &[0; 8]);
        assert_eq!(cache.used, 16);
    }
    #[test]
    fn concurrent_misses_cannot_double_charge_or_override_a_value() {
        let mut cache = Shard::default();
        for _ in 0..4 {
            cache.insert(key(1), Arc::new(vec![3; 8]), 8);
        }
        assert_eq!((cache.used, cache.order.len()), (8, 1));
        assert!(cache.get(&key(2)).is_none());
        assert!(cache.get(&Key { size: 7, ..key(1) }).is_none());
        cache.insert(key(3), Arc::new(vec![0; 9]), 8);
        assert!(cache.get(&key(1)).is_some());
        assert_eq!(budget_mb(Some(8)), 0);
    }

    #[test]
    fn repeated_decode_matches_bytes_and_never_reuses_a_mutated_memory_source() {
        // Two equal-size compressed streams at the same address, shorter than
        // the destination. A cache hit must not change either written length.
        let mut src: [u8; 28] = [
            120, 156, 237, 193, 1, 13, 0, 0, 0, 194, 160, 108, 239, 95, 202, 30, 14, 40, 0, 0, 0,
            160, 115, 3, 255, 173, 16, 61,
        ];
        let mut req = Request {
            options: ZLIB | MEMORY_SOURCE,
            source: src.as_ptr().cast(),
            offset: 0,
            source_size: src.len() as u32,
            destination_size: 8192,
            intermediate_size: 0,
            destination: std::ptr::null_mut(),
            _page_offset: 0,
            tag: 0,
            name: std::ptr::null(),
        };
        assert!(serve_with_limit(&req, 0).is_none());
        let first = serve_with_limit(&req, MIB).unwrap();
        let again = serve_with_limit(&req, MIB).unwrap();
        assert!(Arc::ptr_eq(&first, &again));
        assert_eq!(first.as_slice(), &[0x41; 4096]);
        src.copy_from_slice(&[
            120, 156, 237, 193, 1, 13, 0, 0, 0, 194, 160, 110, 239, 31, 202, 30, 14, 40, 0, 0, 0,
            160, 115, 3, 15, 60, 32, 61,
        ]);
        req.source = src.as_ptr().cast();
        let changed = serve_with_limit(&req, MIB).unwrap();
        assert_eq!(changed.as_slice(), &[0x42; 4096]);
        req.options |= super::super::BCPACK;
        assert!(serve_with_limit(&req, MIB).is_none());
    }

    #[test]
    fn inflate_errors_return_none_and_never_poison_cache() {
        // Corrupt / truncated zlib payload (like an `.rpf` request missing its 4-byte tail)
        // must return `None` so `dstorage::execute` falls through to `unpack` + `retry_archive`.
        let mut buf: [u8; 28] = [0x78, 0x9c, 0xff, 0xff, 0x00, 0xde, 0xad, 0xbe, 0xef, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        let req = Request {
            options: ZLIB | MEMORY_SOURCE,
            source: buf.as_ptr().cast(),
            offset: 0,
            source_size: buf.len() as u32,
            destination_size: 64 << 10,
            intermediate_size: 0,
            destination: std::ptr::null_mut(),
            _page_offset: 0,
            tag: 0,
            name: std::ptr::null(),
        };
        assert!(serve_with_limit(&req, MIB).is_none());
        assert!(serve_with_limit(&req, MIB).is_none());
        let corrupt_key = Key {
            source: Source::Memory(*blake3::hash(&buf).as_bytes()),
            size: 64 << 10,
        };
        assert!(
            shard(&corrupt_key).lock().unwrap_or_else(|e| e.into_inner()).get(&corrupt_key).is_none(),
            "failed decode must never insert an entry into the cache"
        );
        // Valid zlib payload afterwards still decodes and caches cleanly.
        buf.copy_from_slice(&[
            120, 156, 237, 193, 1, 13, 0, 0, 0, 194, 160, 108, 239, 95, 202, 30, 14, 40, 0, 0, 0,
            160, 115, 3, 255, 173, 16, 61,
        ]);
        let ok = serve_with_limit(&req, MIB).expect("valid payload must decode after error");
        assert_eq!(ok.as_slice(), &[0x41; 4096]);
    }

    #[test]
    fn budget_tiers_match_the_launcher_at_every_reported_size() {
        let tiers = [
            (None, 0),
            (Some(0), 0),
            (Some(15_359), 0),
            (Some(15_360), 192),
            (Some(16_234), 192),
            (Some(16_384), 192),
            (Some(22_528), 192),
            (Some(24_383), 192),
            (Some(32_607), 192),
            (Some(32_767), 192),
            (Some(32_768), 192),
            (Some(32_769), 512),
            (Some(49_151), 512),
            (Some(49_152), 768),
            (Some(65_311), 768),
            (Some(65_536), 768),
        ];
        for (ram, mb) in tiers {
            assert_eq!(budget_mb(ram), mb, "{ram:?}");
        }
    }

    fn file_key(generation: u64, offset: u64) -> Key {
        Key {
            source: Source::File {
                generation,
                offset,
                bytes: 4,
            },
            size: 8,
        }
    }

    #[test]
    fn purging_a_closed_generation_reclaims_its_bytes_and_keeps_live_ones() {
        let mut cache = Shard::default();
        let memory = Key {
            source: Source::Memory([7; 32]),
            size: 8,
        };
        cache.insert(file_key(1, 0), Arc::new(vec![1; 8]), 64);
        cache.insert(file_key(2, 0), Arc::new(vec![2; 16]), 64);
        cache.insert(file_key(1, 4096), Arc::new(vec![3; 8]), 64);
        cache.insert(memory, Arc::new(vec![4; 8]), 64);
        let loaned = cache.get(&file_key(1, 0)).unwrap();
        assert_eq!(cache.used, 40);

        let dead = cache.purge_generation(1);
        assert_eq!(dead.iter().map(|v| v.capacity()).sum::<usize>(), 16);
        assert_eq!(cache.used, 24);
        assert_eq!(cache.order.len(), 2);
        assert!(!cache.files.contains_key(&1));
        assert!(cache.get(&file_key(1, 0)).is_none());
        assert!(cache.get(&file_key(1, 4096)).is_none());
        assert_eq!(cache.get(&file_key(2, 0)).unwrap().as_slice(), &[2; 16]);
        assert_eq!(cache.get(&memory).unwrap().as_slice(), &[4; 8]);
        assert_eq!(loaned.as_slice(), &[1; 8]);

        assert!(cache.purge_generation(1).is_empty());
        assert!(cache.purge_generation(3).is_empty());
        assert_eq!(cache.used, 24);

        for i in 0..8 {
            cache.insert(file_key(5, i * 4096), Arc::new(vec![5; 8]), 64);
        }
        assert_eq!(cache.used, 64);
        assert!(cache.order.len() <= 8);
        assert_eq!(cache.files.values().sum::<usize>(), cache.order.len() - 1);
    }

    #[test]
    fn closing_a_file_purges_its_generation_from_every_shard() {
        let generation = u64::MAX - 0x5eed;
        let keys: Vec<Key> = (0..64).map(|i| file_key(generation, i * 65536)).collect();
        let survivor = file_key(generation - 1, 0);
        for key in keys.iter().chain([&survivor]) {
            shard(key).lock().unwrap().insert(*key, Arc::new(vec![9; 8]), 1 << 20);
        }
        let touched: std::collections::HashSet<usize> =
            keys.iter().map(|key| shard(key) as *const Mutex<Shard> as usize).collect();
        assert!(touched.len() > 1);

        assert_eq!(purge_generation(generation), 64 * 8);
        for key in &keys {
            assert!(shard(key).lock().unwrap().get(key).is_none());
        }
        assert!(shard(&survivor).lock().unwrap().get(&survivor).is_some());
        assert_eq!(purge_generation(generation), 0);
        assert_eq!(purge_generation(generation - 1), 8);
    }

    #[test]
    fn dropping_a_file_purges_its_generation() {
        let path = std::env::temp_dir().join(format!("larp-inflate-purge-{}", std::process::id()));
        std::fs::write(&path, b"x").unwrap();
        let file = super::super::File::new(std::fs::File::open(&path).unwrap(), None, None);
        let key = file_key(file.generation, 0);
        shard(&key).lock().unwrap().insert(key, Arc::new(vec![1; 8]), 1 << 20);
        assert!(shard(&key).lock().unwrap().get(&key).is_some());
        drop(file);
        assert!(shard(&key).lock().unwrap().get(&key).is_none());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn source_ranges_and_output_limits_distinguish_entries() {
        let original = key(1);
        let mut other = original;
        if let Source::File { ref mut offset, .. } = other.source {
            *offset = 65536;
        }
        assert_ne!(original, other);
        if let Source::File {
            ref mut offset,
            ref mut bytes,
            ..
        } = other.source
        {
            *offset = 0;
            *bytes += 1;
        }
        assert_ne!(original, other);
        assert_ne!(original, key(2));
    }
}
