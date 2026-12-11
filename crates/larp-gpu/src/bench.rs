use larp_core::bench::{self, Counter, Gauge};
use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

use crate::hostmem::Place;

pub(crate) fn start() {
    for counter in [Counter::SkippedDraws, Counter::SnapshotBytes, Counter::SnapshotBuffers, Counter::CardedBytes] {
        bench::track(counter);
    }
    bench::sampler(sample);
}

pub(crate) fn skipped_draw() {
    bench::add(Counter::SkippedDraws, 1);
}

pub(crate) fn upscaled(render: [u32; 2], upscale: [u32; 2]) {
    bench::set(Gauge::RenderWidth, u64::from(render[0]));
    bench::set(Gauge::RenderHeight, u64::from(render[1]));
    bench::set(Gauge::UpscaleWidth, u64::from(upscale[0]));
    bench::set(Gauge::UpscaleHeight, u64::from(upscale[1]));
}

fn sample() {
    bench::put(Counter::Draws, crate::draw::drawn());
    bench::put(Counter::Dispatches, crate::draw::dispatched());
    bench::put(Counter::PsosCompiled, crate::pipeline::host_counts()[0]);
    if let Some(misses) = crate::rt::instance_misses() {
        bench::put(Counter::RtMissingBlas, u64::from(misses));
    }
    bench::set(Gauge::PixMarkers, 0);
    if let Some(host) = crate::host::host() {
        bench::set(Gauge::GpuUploadHeapSupported, u64::from(host.gpu_upload_heaps()));
    }
    let account = crate::hostmem::now();
    let pools = |place: Place| account.pools.iter().map(|pool| pool[place as usize]).sum();
    bench::set(Gauge::CardPoolBytes, pools(Place::Card));
    bench::set(Gauge::PcPoolBytes, pools(Place::Pc));
    bench::set(Gauge::CardHeapFreeBytes, account.free[Place::Card as usize]);
    bench::set(Gauge::PcHeapFreeBytes, account.free[Place::Pc as usize]);
    let [copies, befores] = crate::shadow::card_bytes();
    bench::set(Gauge::CardCopyBytes, copies);
    bench::set(Gauge::CardCopyBeforeBytes, befores);
    process_memory();
}

fn process_memory() {
    let mut counters = PROCESS_MEMORY_COUNTERS { cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32, ..Default::default() };
    if unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, counters.cb) } == 0 {
        return;
    }
    bench::set(Gauge::CommitChargeBytes, counters.PagefileUsage as u64);
    bench::set(Gauge::CommitChargePeakBytes, counters.PeakPagefileUsage as u64);
    bench::set(Gauge::CommitChargePeakMib, counters.PeakPagefileUsage as u64 >> 20);
    bench::set(Gauge::WorkingSetBytes, counters.WorkingSetSize as u64);
    bench::set(Gauge::WorkingSetPeakBytes, counters.PeakWorkingSetSize as u64);
}
