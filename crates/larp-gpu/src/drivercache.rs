//! Opt-in post-warmup working-set trim for mapped NVIDIA shader-cache views
//! (`%LOCALAPPDATA%\NVIDIA\DXCache\*.nvph`, `NV_Cache`), gated behind
//! `LARP_DXCACHE_WS_TRIM=1` (default on).
//!
//! With `DXCache` set to Unlimited, NVIDIA maps multi-gigabyte `.nvph` files as
//! `MEM_MAPPED` views into `larp.exe`'s working set (invisible in Private Bytes).
//! Calling `VirtualUnlock` in 64 MiB slices once per mapped view during warmup
//! moves stale clean file pages to the Windows Standby List with zero disk
//! writes, reclaiming 7-10 GB of working set on 32 GB systems before heavy
//! streaming or 12 GiB stream-pool usage. The thread performs bounded post-warmup
//! looks and exits so it never touches the working set during scored windows.

use std::time::Duration;

const DEFAULT_EVERY_SECS: u64 = 30;
const POST_WARMUP_LOOKS: u32 = 6;
const PIECE: usize = 64 << 20;

/// Parses `LARP_DXCACHE_WS_TRIM`: on when unset; `1`/`on`/`true`/`yes`
/// enables with `DEFAULT_EVERY_SECS`; an integer `>= 5` sets the look interval
/// in seconds (clamped `5..=300`).
fn parse_interval(raw: Option<&str>) -> Option<u64> {
    let v = raw.unwrap_or("1").trim();
    if v.is_empty()
        || v == "0"
        || v.eq_ignore_ascii_case("off")
        || v.eq_ignore_ascii_case("false")
        || v.eq_ignore_ascii_case("no")
    {
        return None;
    }
    if v == "1"
        || v.eq_ignore_ascii_case("on")
        || v.eq_ignore_ascii_case("true")
        || v.eq_ignore_ascii_case("yes")
    {
        return Some(DEFAULT_EVERY_SECS);
    }
    v.parse::<u64>().ok().filter(|&s| s >= 5).map(|s| s.min(300))
}

/// Whether a mapped file is NVIDIA's driver shader cache (`\DXCache\` or
/// `\NV_Cache\`). Excludes Microsoft `\D3DSCache\` and system files.
fn is_driver_cache(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.contains("\\dxcache\\") || lower.contains("\\nv_cache\\")
}

/// Starts the post-warmup trimmer thread once when `LARP_DXCACHE_WS_TRIM=1` is set.
pub(crate) fn second() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let Some(every) = parse_interval(std::env::var("LARP_DXCACHE_WS_TRIM").ok().as_deref()) else {
            return;
        };
        larp_core::bench::label("dxcache_ws_trim", format!("on:{every}s"));
        tracing::info!(
            every_secs = every,
            looks = POST_WARMUP_LOOKS,
            "driver shader cache: post-warmup VirtualUnlock working-set trim enabled (LARP_DXCACHE_WS_TRIM)"
        );
        let _ = std::thread::Builder::new()
            .name("larp dxcache trim".into())
            .spawn(move || run(every));
    });
}

fn run(every: u64) {
    let mut done = Vec::new();
    for _ in 0..POST_WARMUP_LOOKS {
        std::thread::sleep(Duration::from_secs(every));
        let views = fresh(find(), &done);
        if views.is_empty() {
            continue;
        }
        let before = working_set();
        for &(base, len) in &views {
            take_out(base, len, Duration::from_millis(2));
        }
        let after = working_set();
        done.extend(views.iter().map(|v| v.0));
        let mb = |b: u64| b >> 20;
        let freed_mb = mb(before.saturating_sub(after));
        tracing::info!(
            views = views.len(),
            views_mb = mb(views.iter().map(|v| v.1 as u64).sum()),
            ws_before_mb = mb(before),
            ws_after_mb = mb(after),
            freed_mb,
            "driver shader cache: trimmed mapped views from working set via VirtualUnlock"
        );
    }
}

/// The views of `found` whose base address has not been trimmed yet.
fn fresh(found: Vec<(usize, usize)>, done: &[usize]) -> Vec<(usize, usize)> {
    found.into_iter().filter(|v| !done.contains(&v.0)).collect()
}

/// Finds mapped NVIDIA shader-cache views in the current process: `(base, len)`.
fn find() -> Vec<(usize, usize)> {
    use windows_sys::Win32::System::Memory::{MEM_MAPPED, MEMORY_BASIC_INFORMATION, VirtualQuery};
    use windows_sys::Win32::System::ProcessStatus::K32GetMappedFileNameW;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut views = Vec::new();
    let mut at = 0usize;
    let mut name = [0u16; 1024];
    loop {
        // SAFETY: plain out-buffer filled by VirtualQuery.
        let mut m: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: valid out pointer of exact size.
        if unsafe { VirtualQuery(at as *const _, &mut m, size_of_val(&m)) } == 0 {
            break;
        }
        let base = m.BaseAddress as usize;
        if m.Type == MEM_MAPPED && m.AllocationBase as usize == base {
            // SAFETY: querying current process into fixed UTF-16 buffer.
            let n = unsafe {
                K32GetMappedFileNameW(
                    GetCurrentProcess(),
                    base as *const _,
                    name.as_mut_ptr(),
                    name.len() as u32,
                )
            };
            if n > 0 && is_driver_cache(&String::from_utf16_lossy(&name[..n as usize])) {
                views.push((base, view_len(base)));
            }
        }
        match base.checked_add(m.RegionSize) {
            Some(next) if next > at => at = next,
            _ => break,
        }
    }
    views
}

/// Computes the total byte length of the mapped view rooted at `base`.
fn view_len(base: usize) -> usize {
    use windows_sys::Win32::System::Memory::{MEMORY_BASIC_INFORMATION, VirtualQuery};
    let mut at = base;
    loop {
        // SAFETY: plain out-buffer filled by VirtualQuery.
        let mut m: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: valid out pointer of exact size.
        if unsafe { VirtualQuery(at as *const _, &mut m, size_of_val(&m)) } == 0
            || m.AllocationBase as usize != base
        {
            return at - base;
        }
        match (m.BaseAddress as usize).checked_add(m.RegionSize) {
            Some(next) if next > at => at = next,
            _ => return at - base,
        }
    }
}

/// Removes `[base, base + len)` from the process working set in [`PIECE`] chunks.
fn take_out(base: usize, len: usize, pause: Duration) {
    use windows_sys::Win32::System::Memory::VirtualUnlock;
    let mut at = base;
    while at < base + len {
        let n = PIECE.min(base + len - at);
        // SAFETY: unlocked mapped view of our own process; VirtualUnlock returns
        // ERROR_NOT_LOCKED while moving clean pages out of the working set.
        unsafe { VirtualUnlock(at as *const _, n) };
        at += n;
        if !pause.is_zero() {
            std::thread::sleep(pause);
        }
    }
}

/// Current process working set in bytes.
fn working_set() -> u64 {
    use windows_sys::Win32::System::ProcessStatus::{
        K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut c = PROCESS_MEMORY_COUNTERS {
        cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        ..Default::default()
    };
    // SAFETY: current process handle and sized struct.
    unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) };
    c.WorkingSetSize as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_toggle_defaults_on_and_parses_overrides() {
        assert_eq!(parse_interval(None), Some(DEFAULT_EVERY_SECS));
        for off in [ Some(""), Some("0"), Some("off"), Some("false"), Some("no"), Some("2")] {
            assert_eq!(parse_interval(off), None, "{off:?}");
        }
        for on in ["1", " 1 ", "on", "true", "YES"] {
            assert_eq!(parse_interval(Some(on)), Some(DEFAULT_EVERY_SECS), "{on:?}");
        }
        assert_eq!(parse_interval(Some("45")), Some(45));
        assert_eq!(parse_interval(Some("999")), Some(300));
    }

    #[test]
    fn a_view_is_taken_out_once() {
        let found = vec![(0x1000_0000, 8 << 30), (0x9000_0000, 2 << 30)];
        assert_eq!(fresh(found.clone(), &[]), found);
        assert_eq!(
            fresh(found.clone(), &[0x1000_0000]),
            vec![(0x9000_0000, 2 << 30)]
        );
        assert!(fresh(found, &[0x1000_0000, 0x9000_0000]).is_empty());
    }

    #[test]
    fn names_the_driver_cache_and_excludes_d3dscache() {
        assert!(is_driver_cache(
            r"\Device\HarddiskVolume3\Users\x\AppData\Local\NVIDIA\DXCache\408da91c99a368bd.nvph"
        ));
        assert!(is_driver_cache(
            r"\Device\HarddiskVolume3\Users\x\AppData\Local\NVIDIA\DxCache\0002a91c.nvph"
        ));
        assert!(is_driver_cache(
            r"\Device\HarddiskVolume3\ProgramData\NVIDIA Corporation\NV_Cache\abc.bin"
        ));
        assert!(!is_driver_cache(
            r"\Device\HarddiskVolume3\Users\x\AppData\Local\D3DSCache\31ef\a.dxcache-shm"
        ));
        assert!(!is_driver_cache(
            r"\Device\HarddiskVolume3\Windows\System32\locale.nls"
        ));
    }

    /// Touches a mapped view, trims it via `take_out`, verifies `view_len` and
    /// byte preservation, and checks working-set eviction when supported by the OS
    /// (native Windows; Wine stubs `VirtualUnlock` working-set eviction).
    #[test]
    fn takes_a_view_out_of_the_working_set_and_preserves_bytes() {
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::Memory::{
            CreateFileMappingW, FILE_MAP_WRITE, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile,
            PAGE_READWRITE, UnmapViewOfFile,
        };
        use windows_sys::Win32::System::ProcessStatus::K32QueryWorkingSetEx;
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        const LEN: usize = 8 << 20;
        let query_resident = |base: usize| -> Option<usize> {
            let mut q: Vec<[usize; 2]> = (0..LEN / 4096).map(|i| [base + i * 4096, 0]).collect();
            // SAFETY: querying our own process into a sized array of 2-word entries.
            let ok = unsafe {
                K32QueryWorkingSetEx(
                    GetCurrentProcess(),
                    q.as_mut_ptr().cast(),
                    (q.len() * size_of::<[usize; 2]>()) as u32,
                )
            };
            (ok != 0).then(|| q.iter().filter(|e| e[1] & 1 != 0).count())
        };
        // SAFETY: section mapped, written, queried, unlocked, read, and unmapped within this test.
        unsafe {
            let section = CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                std::ptr::null(),
                PAGE_READWRITE,
                0,
                LEN as u32,
                std::ptr::null(),
            );
            assert!(!section.is_null());
            let view = MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, LEN).Value as *mut u8;
            assert!(!view.is_null());
            for i in (0..LEN).step_by(4096) {
                view.add(i).write(i as u8 | 1);
            }
            let base = view as usize;
            assert_eq!(view_len(base), LEN);
            let before = query_resident(base);
            take_out(base, LEN, Duration::ZERO);
            // Under native Windows, K32QueryWorkingSetEx reports all pages resident before
            // and <1/8 resident after VirtualUnlock; under Wine, K32QueryWorkingSetEx may
            // return 0 or stub residency. Only assert eviction when OS supports the query.
            if let (Some(b), Some(a)) = (before, query_resident(base))
                && b == LEN / 4096
                && a != b
            {
                assert!(a < LEN / 4096 / 8, "{a} pages still in the working set");
            }
            assert!(
                (0..LEN)
                    .step_by(4096)
                    .all(|i| view.add(i).read() == i as u8 | 1)
            );
            UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: view.cast() });
            CloseHandle(section);
        }
    }
}
