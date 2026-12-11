//! `LARP_INFLATE=fast` (default; use `off` for zlib-rs): the requests' zlib streams
//! inflated by libdeflate (`libdeflater`, Apache-2.0; libdeflate itself MIT),
//! one call into the destination, which is the whole output already: no
//! stream state, no window.
//!
//! Same answers as zlib-rs ([`super::zlib_rs_into`]): the bytes written for
//! a whole stream that fits (one shorter than the destination passes), and
//! `INVALID_DATA` for any stream that is damaged, cut short or larger than
//! the destination. Bytes after the stream's end are not read.

use std::sync::OnceLock;

use super::{HRESULT, INVALID_DATA};

fn parse_fast(value: Option<&str>) -> bool {
    value.is_none_or(|v| v.trim().eq_ignore_ascii_case("fast"))
}

/// Whether `LARP_INFLATE=fast` (asked once).
pub(super) fn fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = parse_fast(std::env::var("LARP_INFLATE").ok().as_deref());
        if on {
            tracing::info!("dstorage: zlib streams inflated by libdeflate (LARP_INFLATE=fast)");
        }
        on
    })
}

/// The zlib stream `source` inflated into `out` by libdeflate: the bytes
/// written.
pub(super) fn fast_into(source: &[u8], out: &mut [u8]) -> Result<usize, HRESULT> {
    thread_local! {
        static INFLATE: std::cell::RefCell<libdeflater::Decompressor> =
            std::cell::RefCell::new(libdeflater::Decompressor::new());
    }
    INFLATE.with_borrow_mut(|d| {
        d.zlib_decompress(source, out).map_err(|e| {
            tracing::debug!(?e, "dstorage: zlib stream (libdeflate)");
            INVALID_DATA
        })
    })
}

#[cfg(test)]
mod tests {
    use super::super::zlib_rs_into;
    use super::*;

    #[test]
    fn fast_inflate_defaults_on_and_can_be_disabled() {
        assert!(parse_fast(None));
        assert!(parse_fast(Some(" FAST ")));
        assert!(!parse_fast(Some("0")));
        assert!(!parse_fast(Some("off")));
        assert!(!parse_fast(Some("zlib-rs")));
    }

    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
    }

    /// `raw` as a zlib stream by zlib-rs at `level`.
    fn zlib(raw: &[u8], level: i32) -> Vec<u8> {
        let mut out = vec![0u8; zlib_rs::compress_bound(raw.len())];
        let (n, rc) = zlib_rs::compress_slice(&mut out, raw, zlib_rs::DeflateConfig::new(level));
        assert_eq!(rc, zlib_rs::ReturnCode::Ok);
        let n = n.len();
        out.truncate(n);
        out
    }

    /// `raw` as a zlib stream by libdeflate at `level`.
    fn libdeflate(raw: &[u8], level: i32) -> Vec<u8> {
        let mut c = libdeflater::Compressor::new(libdeflater::CompressionLvl::new(level).unwrap());
        let mut out = vec![0u8; c.zlib_compress_bound(raw.len())];
        let n = c.zlib_compress(raw, &mut out).unwrap();
        out.truncate(n);
        out
    }

    /// Data of several kinds: random, runs, text-like, structured records,
    /// zeros, short and long.
    fn corpus() -> Vec<Vec<u8>> {
        let mut rng = Rng(0x5EED_1234);
        let mut sets = vec![Vec::new(), vec![0], vec![0u8; 1 << 20], b"a".repeat(70_000)];
        for len in [1usize, 31, 300, 4096, 65_537, 1 << 20] {
            sets.push((0..len).map(|_| rng.next() as u8).collect());
            // Low-entropy: a few symbols.
            sets.push((0..len).map(|_| b"abcd"[(rng.next() % 4) as usize]).collect());
            // Structured: 32-byte records with a counter and repeated fields.
            sets.push(
                (0..len)
                    .map(|i| match i % 32 {
                        0..4 => ((i / 32) >> (8 * (i % 4))) as u8,
                        4..12 => 0x7F,
                        _ => (i % 7) as u8,
                    })
                    .collect(),
            );
            // Text with long-distance repeats.
            let words = ["texture ", "mesh ", "streamed ", "chunk ", "porch "];
            let mut text = Vec::with_capacity(len);
            while text.len() < len {
                text.extend_from_slice(words[(rng.next() % 5) as usize].as_bytes());
            }
            text.truncate(len);
            sets.push(text);
        }
        sets
    }

    /// Both paths into a destination of `size`.
    fn both(stream: &[u8], size: usize) -> (Result<Vec<u8>, HRESULT>, Result<Vec<u8>, HRESULT>) {
        let run = |f: fn(&[u8], &mut [u8]) -> Result<usize, HRESULT>| {
            let mut out = vec![0xAAu8; size];
            f(stream, &mut out).map(|n| {
                out.truncate(n);
                out
            })
        };
        (run(zlib_rs_into), run(fast_into))
    }

    /// Every corpus set, compressed by zlib-rs and by libdeflate at several
    /// levels, inflates to the same bytes by both paths, into a destination
    /// of its size and into a larger one.
    #[test]
    fn round_trip_identical() {
        for raw in corpus() {
            for level in [1, 6, 9] {
                for stream in [zlib(&raw, level), libdeflate(&raw, level)] {
                    for size in [raw.len(), raw.len() + 100] {
                        let (old, new) = both(&stream, size);
                        assert_eq!(old.as_deref(), Ok(&raw[..]), "zlib-rs, {} bytes, level {level}", raw.len());
                        assert_eq!(new.as_deref(), Ok(&raw[..]), "libdeflate, {} bytes, level {level}", raw.len());
                    }
                }
            }
        }
    }

    /// A destination too small, a stream cut short anywhere, a damaged byte
    /// or checksum, a bad header: both paths fail, with `INVALID_DATA`. A
    /// damaged byte that still makes a valid stream gives the same bytes by
    /// both.
    #[test]
    fn errors_alike() {
        let mut rng = Rng(0xC0FF_EE00);
        for raw in corpus().into_iter().filter(|r| !r.is_empty() && r.len() <= 1 << 20) {
            let stream = zlib(&raw, 6);
            // Too small a destination.
            let (old, new) = both(&stream, raw.len() - 1);
            assert_eq!((old, new), (Err(INVALID_DATA), Err(INVALID_DATA)));
            // Cut short.
            for cut in [0, 1, 2, stream.len() / 2, stream.len() - 4, stream.len() - 1] {
                let (old, new) = both(&stream[..cut], raw.len());
                assert_eq!((old, new), (Err(INVALID_DATA), Err(INVALID_DATA)), "cut at {cut} of {}", stream.len());
            }
            // The checksum, then the header.
            let mut bad = stream.clone();
            *bad.last_mut().unwrap() ^= 1;
            assert_eq!(both(&bad, raw.len()), (Err(INVALID_DATA), Err(INVALID_DATA)));
            let mut bad = stream.clone();
            bad[0] = 0x79;
            assert_eq!(both(&bad, raw.len()), (Err(INVALID_DATA), Err(INVALID_DATA)));
            // Damaged bytes in the body: whatever either says, both say it.
            for _ in 0..20 {
                let mut bad = stream.clone();
                let at = 2 + (rng.next() as usize) % (stream.len() - 2);
                bad[at] ^= 1 << (rng.next() % 8);
                let (old, new) = both(&bad, raw.len());
                assert_eq!(old.is_ok(), new.is_ok(), "damaged at {at}");
                if let (Ok(a), Ok(b)) = (&old, &new) {
                    assert_eq!(a, b);
                }
            }
        }
    }

    /// Bytes after the stream's end are not read by either path.
    #[test]
    fn trailing_bytes_ignored() {
        let raw = b"streamed chunk ".repeat(1000);
        let mut stream = zlib(&raw, 6);
        stream.extend_from_slice(&[0xFF; 37]);
        let (old, new) = both(&stream, raw.len());
        assert_eq!(old.as_deref(), Ok(&raw[..]));
        assert_eq!(new.as_deref(), Ok(&raw[..]));
    }

    /// An empty stream into no room, and a non-empty one into no room.
    #[test]
    fn empty_destination() {
        assert_eq!(both(&zlib(&[], 6), 0), (Ok(Vec::new()), Ok(Vec::new())));
        assert_eq!(both(&zlib(b"x", 6), 0), (Err(INVALID_DATA), Err(INVALID_DATA)));
    }

    /// MB/s of output for both paths (`cargo test -p larp-hle --release --
    /// --ignored inflate_speed --nocapture`).
    #[test]
    #[ignore]
    fn inflate_speed() {
        let corpus = corpus();
        let streams: Vec<(Vec<u8>, usize)> = corpus.iter().map(|r| (zlib(r, 6), r.len())).collect();
        let total: usize = streams.iter().map(|s| s.1).sum::<usize>() * 20;
        for (name, f) in [("zlib-rs", zlib_rs_into as fn(&[u8], &mut [u8]) -> Result<usize, HRESULT>), ("libdeflate", fast_into)] {
            let mut out = vec![0u8; 4 << 20];
            let at = std::time::Instant::now();
            for _ in 0..20 {
                for (stream, len) in &streams {
                    assert_eq!(f(stream, &mut out[..*len]), Ok(*len));
                }
            }
            let s = at.elapsed().as_secs_f64();
            println!("{name}: {:.0} MB/s ({total} bytes in {s:.3} s)", total as f64 / 1e6 / s);
        }
    }
}
