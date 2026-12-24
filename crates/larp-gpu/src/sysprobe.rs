use windows::Win32::Graphics::Dxgi::Common::DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020;
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_FEATURE_PRESENT_ALLOW_TEARING, IDXGIAdapter1, IDXGIFactory1,
    IDXGIFactory5, IDXGIOutput6,
};
use windows::core::{BOOL, Interface};

/// NVIDIA GPU architecture generation detected from DXGI adapter description.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NvidiaGen {
    Blackwell,
    Ada,
    Ampere,
    Turing,
    Older,
}

/// Classifies an NVIDIA DXGI adapter description into its architecture generation,
/// preserving Turing (RTX 20) distinct from Ampere (RTX 30).
pub fn classify_nvidia_gen(description: &str) -> NvidiaGen {
    let upper = description.to_ascii_uppercase();
    let has_ada = upper.split(|c: char| !c.is_ascii_alphanumeric()).any(|w| w == "ADA");
    if (upper.contains("RTX 50") && !upper.contains("QUADRO")) || upper.contains("BLACKWELL") {
        NvidiaGen::Blackwell
    } else if has_ada || upper.contains("L40") || (upper.contains("RTX 40") && !upper.contains("QUADRO")) {
        NvidiaGen::Ada
    } else if upper.contains("RTX 30") || upper.contains("RTX A") {
        NvidiaGen::Ampere
    } else if upper.contains("RTX 20") || upper.contains("QUADRO RTX") || upper.contains("TITAN RTX") {
        NvidiaGen::Turing
    } else {
        NvidiaGen::Older
    }
}

/// What a standalone DXGI factory reports about the machine, read without creating a device.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DisplayFacts {
    pub vendor_id: u32,
    pub dedicated_vram: u64,
    pub nvidia_gen: Option<NvidiaGen>,
    pub hdr_capable: Option<bool>,
    pub vrr_capable: Option<bool>,
}

/// The vendor and usable dedicated VRAM of the hardware adapter with the most VRAM.
pub fn adapter_info() -> Option<(u32, u64)> {
    let factory = factory()?;
    let (vendor, dedicated, _, _) = largest_adapter(&factory)?;
    Some((vendor, crate::cardmem::effective_dedicated_vram(dedicated)))
}

/// The adapter facts plus an HDR output and tearing support, so the settings resolver can run
/// before the D3D12 host exists. `None` means the probe could not confirm the capability.
pub fn display_facts() -> Option<DisplayFacts> {
    let factory = factory()?;
    let (vendor_id, dedicated, nvidia_gen, adapter) = largest_adapter(&factory)?;
    Some(DisplayFacts {
        vendor_id,
        dedicated_vram: crate::cardmem::effective_dedicated_vram(dedicated),
        nvidia_gen,
        hdr_capable: hdr_output(&adapter),
        vrr_capable: tearing(&factory),
    })
}

fn factory() -> Option<IDXGIFactory1> {
    unsafe { CreateDXGIFactory1().ok() }
}

fn largest_adapter(factory: &IDXGIFactory1) -> Option<(u32, u64, Option<NvidiaGen>, IDXGIAdapter1)> {
    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory2, DXGI_ADAPTER_FLAG_REMOTE, DXGI_CREATE_FACTORY_FLAGS,
        DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE,
    };

    // Try high-performance GPU enumeration first (selects discrete dGPU over iGPU)
    let mut maybe_factory6 = None;
    let create_result = unsafe { CreateDXGIFactory2::<windows::Win32::Graphics::Dxgi::IDXGIFactory6>(DXGI_CREATE_FACTORY_FLAGS(0)) };
    if create_result.is_ok() {
        maybe_factory6 = Some(create_result.unwrap());
    }

    if let Some(factory6) = maybe_factory6 {
        let mut idx = 0u32;
        loop {
            let adapter_result = unsafe {
                factory6.EnumAdapterByGpuPreference::<windows::Win32::Graphics::Dxgi::IDXGIAdapter1>(
                    idx, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE,
                )
            };
            match adapter_result {
                Ok(adapter) => {
                    idx += 1;
                    let desc_result = unsafe { adapter.GetDesc1() };
                    match desc_result {
                        Ok(desc) => {
                            if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 {
                                continue;
                            }
                            let vram = desc.DedicatedVideoMemory as u64;
                            let nvidia_gen = (desc.VendorId == 0x10DE).then(|| {
                                let len = desc.Description.iter().position(|&c| c == 0).unwrap_or(desc.Description.len());
                                classify_nvidia_gen(&String::from_utf16_lossy(&desc.Description[..len]))
                            });
                            // If we got a discrete NVIDIA adapter, use it immediately (don't fall back to iGPU)
                            if desc.VendorId == 0x10DE {
                                return Some((desc.VendorId, vram, nvidia_gen, adapter));
                            }
                        }
                        Err(_) => {
                            continue;
                        }
                    }
                }
                Err(_) => {
                    break;
                }
            }
        }
        // If no NVIDIA adapter found via high-performance enumeration, fall through to original logic
    }
    // Fall back to the original largest-adapter scan for non-DXGI1.6 factories
    // or when DXGIFactory6 is not available
    let mut best: Option<(u32, u64, Option<NvidiaGen>, IDXGIAdapter1)> = None;
    for idx in 0.. {
        let adapter_result = unsafe { factory.EnumAdapters1(idx) };
        match adapter_result {
            Ok(adapter) => {
                let desc_result = unsafe { adapter.GetDesc1() };
                match desc_result {
                    Ok(desc) => {
                        if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 {
                            continue;
                        }
                        let vram = desc.DedicatedVideoMemory as u64;
                        if best.as_ref().is_none_or(|(_, most, _, _)| vram > *most) {
                            let nvidia_gen = (desc.VendorId == 0x10DE).then(|| {
                                let len = desc.Description.iter().position(|&c| c == 0).unwrap_or(desc.Description.len());
                                classify_nvidia_gen(&String::from_utf16_lossy(&desc.Description[..len]))
                            });
                            best = Some((desc.VendorId, vram, nvidia_gen, adapter));
                        }
                    }
                    Err(_) => {
                        continue;
                    }
                }
            }
            Err(_) => {
                break;
            }
        }
    }
    best
}

fn hdr_output(adapter: &IDXGIAdapter1) -> Option<bool> {
    (0..)
        .map_while(|idx| unsafe { adapter.EnumOutputs(idx) }.ok())
        .filter_map(|output| output.cast::<IDXGIOutput6>().ok().and_then(|o6| unsafe { o6.GetDesc1() }.ok()))
        .any(|desc| desc.ColorSpace == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020)
        .then_some(true)
}

fn tearing(factory: &IDXGIFactory1) -> Option<bool> {
    let factory5 = factory.cast::<IDXGIFactory5>().ok()?;
    let mut allowed = BOOL(0);
    unsafe {
        factory5
            .CheckFeatureSupport(
                DXGI_FEATURE_PRESENT_ALLOW_TEARING,
                (&raw mut allowed).cast(),
                size_of_val(&allowed) as u32,
            )
            .ok()?;
    }
    Some(allowed.as_bool())
}