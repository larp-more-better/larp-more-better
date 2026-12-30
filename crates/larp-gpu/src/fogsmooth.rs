//! Depth-aware spatial smoothing behind the title's temporal fog/smoke
//! reconstruction dispatches (`fogsmooth/fog_even.hlsl`).
//!
//! Adapted from Darner (`render/smooth/fog.rs` + `shaders/fog_even.hlsl`) and
//! PengVIn's `external/fog.comp` (GPL-3.0-or-later).
//!
//! The title traces one fog texel in four per frame and reprojects the other
//! three from history. Where lighting or camera motion shifts, new and old
//! samples form a 4-texel checkerboard/static-grid pattern (particularly visible
//! on AMD RDNA). Running a 2-pass separable 5-tap depth-aware filter (`[1, 0]`
//! then `[0, 1]`) immediately after the reconstruction pass smooths the output
//! consumed by the rest of the frame without touching the persistent history
//! textures or altering any translated shader key.
//!
//! Opt-in (`LARP_FOG_SMOOTHING=1|on|true|yes`, off by default).

use std::mem::ManuallyDrop;
use std::sync::atomic::{AtomicU8, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

use crate::barriers::{
    ACCESS_COMMON, ACCESS_SHADER_RESOURCE, ACCESS_UNORDERED_ACCESS, LAYOUT_COMMON,
    LAYOUT_SHADER_RESOURCE, LAYOUT_UNORDERED_ACCESS, SYNC_ALL, SYNC_COMPUTE_SHADING, Texture,
    record_textures, whole_transition,
};
use crate::descriptor::View;
use crate::host::HostList;

/// Table 1 entry indices for the whole-picture fog reconstruction passes
/// (`db967f7b25eba39a`, `e1a4af1d3785a7ab`, offset `0`) and the classified tile
/// pass (`982f3cccd5c04294`, offset `+1`). Each table entry is 32 bytes (8 dwords).
const DEPTH_ENTRY: u32 = 14;
const LIGHT_ENTRY: u32 = 21;
const CLEAR_ENTRY: u32 = 24;

const PROGRAM: &[u8] = include_bytes!("fogsmooth/fog_even.dxil");
const FORMATS: [DXGI_FORMAT; 2] = [DXGI_FORMAT_R32_UINT, DXGI_FORMAT_R10G10B10A2_UNORM];
/// Ring slots in our dedicated descriptor heap (2 passes per frame = 64 frames in flight).
const RUNS: u32 = 128;

pub(crate) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| parse_enabled(std::env::var("LARP_FOG_SMOOTHING").ok().as_deref()))
}

fn parse_enabled(value: Option<&str>) -> bool {
    matches!(
        value.map(|s| s.trim().to_ascii_lowercase()).as_deref(),
        Some("1" | "true" | "on" | "yes")
    )
}

/// Returns the table-1 entry offset if `hash` is one of the title's fog
/// reconstruction compute shaders.
pub(crate) fn moved_for(hash: &str) -> Option<u32> {
    match hash {
        "db967f7b25eba39a" | "e1a4af1d3785a7ab" => Some(0),
        "982f3cccd5c04294" => Some(1),
        _ => None,
    }
}

/// Table-1 dword offsets (`depth`, `light`, `clear`) for a given pass offset.
#[inline]
pub(crate) const fn table_dwords(moved: u32) -> (u64, u64, u64) {
    (
        (DEPTH_ENTRY + moved) as u64 * 8,
        (LIGHT_ENTRY + moved) as u64 * 8,
        (CLEAR_ENTRY + moved) as u64 * 8,
    )
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Bound {
    pub depth: usize,
    pub light: usize,
    pub clear: usize,
}

/// Resolves the three bound textures from table 1 via `lookup(slot, dwords)`.
pub(crate) fn resolve_bound(moved: u32, lookup: impl Fn(usize, u64) -> Option<View>) -> Option<Bound> {
    let (depth_dw, light_dw, clear_dw) = table_dwords(moved);
    let tex_of = |dwords: u64, want_uav: bool| match lookup(1, dwords)? {
        View::Unordered(r, _, _) if want_uav && r != 0 => Some(r),
        View::Shader(r, _) if !want_uav && r != 0 => Some(r),
        View::Shader(r, _) | View::Unordered(r, _, _) if r != 0 => Some(r),
        _ => None,
    };
    Some(Bound {
        depth: tex_of(depth_dw, false)?,
        light: tex_of(light_dw, true)?,
        clear: tex_of(clear_dw, true)?,
    })
}

struct Pass {
    signature: ID3D12RootSignature,
    pipeline: ID3D12PipelineState,
    heap: ID3D12DescriptorHeap,
    step: u32,
    next: u32,
}

impl Pass {
    fn new(device: &ID3D12Device) -> Result<Self, String> {
        let ranges = [
            D3D12_DESCRIPTOR_RANGE1 {
                RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
                NumDescriptors: 3,
                BaseShaderRegister: 0,
                RegisterSpace: 0,
                Flags: D3D12_DESCRIPTOR_RANGE_FLAG_DATA_VOLATILE,
                OffsetInDescriptorsFromTableStart: 0,
            },
            D3D12_DESCRIPTOR_RANGE1 {
                RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_UAV,
                NumDescriptors: 2,
                BaseShaderRegister: 0,
                RegisterSpace: 0,
                Flags: D3D12_DESCRIPTOR_RANGE_FLAG_DATA_VOLATILE,
                OffsetInDescriptorsFromTableStart: 3,
            },
        ];
        let parameters = [
            D3D12_ROOT_PARAMETER1 {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
                Anonymous: D3D12_ROOT_PARAMETER1_0 {
                    Constants: D3D12_ROOT_CONSTANTS {
                        ShaderRegister: 0,
                        RegisterSpace: 0,
                        Num32BitValues: 2,
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
            D3D12_ROOT_PARAMETER1 {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                Anonymous: D3D12_ROOT_PARAMETER1_0 {
                    DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE1 {
                        NumDescriptorRanges: ranges.len() as u32,
                        pDescriptorRanges: ranges.as_ptr(),
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
        ];
        let desc = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
            Version: D3D_ROOT_SIGNATURE_VERSION_1_1,
            Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 {
                Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 {
                    NumParameters: parameters.len() as u32,
                    pParameters: parameters.as_ptr(),
                    ..Default::default()
                },
            },
        };
        // SAFETY: descriptions and bytecode live for the duration of creation calls.
        unsafe {
            let mut blob = None;
            D3D12SerializeVersionedRootSignature(&desc, &mut blob, None)
                .map_err(|e| format!("fog_even root signature serialize: {e}"))?;
            let blob = blob.ok_or("fog_even root signature blob missing")?;
            let bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
            let signature: ID3D12RootSignature = device
                .CreateRootSignature(0, bytes)
                .map_err(|e| format!("fog_even CreateRootSignature: {e}"))?;
            let mut pso_desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: ManuallyDrop::new(Some(signature.clone())),
                CS: D3D12_SHADER_BYTECODE {
                    pShaderBytecode: PROGRAM.as_ptr().cast(),
                    BytecodeLength: PROGRAM.len(),
                },
                ..Default::default()
            };
            let pipeline = device.CreateComputePipelineState(&pso_desc);
            ManuallyDrop::drop(&mut pso_desc.pRootSignature);
            let pipeline = pipeline.map_err(|e| format!("fog_even CreateComputePipelineState: {e}"))?;
            let heap_desc = D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                NumDescriptors: RUNS * 5,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                NodeMask: 0,
            };
            let heap: ID3D12DescriptorHeap = device
                .CreateDescriptorHeap(&heap_desc)
                .map_err(|e| format!("fog_even CreateDescriptorHeap: {e}"))?;
            let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
            Ok(Self { signature, pipeline, heap, step, next: 0 })
        }
    }

    fn dispatch(
        &mut self,
        device: &ID3D12Device,
        list: &HostList,
        along: [u32; 2],
        reads: [(&ID3D12Resource, DXGI_FORMAT); 3],
        writes: [(&ID3D12Resource, DXGI_FORMAT); 2],
        groups: [u32; 2],
    ) {
        let first = self.next * 5;
        self.next = (self.next + 1) % RUNS;
        // SAFETY: live device, open list, descriptors within our shader-visible heap.
        unsafe {
            let start = self.heap.GetCPUDescriptorHandleForHeapStart().ptr;
            let at = |n: usize| D3D12_CPU_DESCRIPTOR_HANDLE {
                ptr: start + (first as usize + n) * self.step as usize,
            };
            for (n, (res, fmt)) in reads.into_iter().enumerate() {
                let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
                    Format: fmt,
                    ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                    Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                    Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                        Texture2D: D3D12_TEX2D_SRV { MipLevels: 1, ..Default::default() },
                    },
                };
                device.CreateShaderResourceView(res, Some(&desc), at(n));
            }
            for (n, (res, fmt)) in writes.into_iter().enumerate() {
                let desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                    Format: fmt,
                    ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
                    ..Default::default()
                };
                device.CreateUnorderedAccessView(res, None::<&ID3D12Resource>, Some(&desc), at(3 + n));
            }
            let cmd = list.list();
            cmd.SetDescriptorHeaps(&[Some(self.heap.clone())]);
            cmd.SetComputeRootSignature(&self.signature);
            cmd.SetPipelineState(&self.pipeline);
            cmd.SetComputeRoot32BitConstants(0, 2, along.as_ptr().cast(), 0);
            let table = self.heap.GetGPUDescriptorHandleForHeapStart().ptr + u64::from(first) * u64::from(self.step);
            cmd.SetComputeRootDescriptorTable(1, D3D12_GPU_DESCRIPTOR_HANDLE { ptr: table });
            cmd.Dispatch(groups[0], groups[1], 1);
        }
    }
}

struct Between {
    size: [u32; 2],
    textures: [ID3D12Resource; 2],
}

struct Kept {
    pass: Option<Pass>,
    /// Separate scratch pair per queue kind (`0` = direct, `1` = async compute)
    /// so cross-queue recording can never alias the same intermediate textures.
    /// In-flight command lists retain their own COM refs via `HostList::keep`,
    /// so replacing a resized entry never destroys a texture before GPU completion.
    between: [Option<Between>; 2],
}

// SAFETY: D3D12 objects are free-threaded; accessed only under `KEPT`'s mutex.
unsafe impl Send for Kept {}

static KEPT: Mutex<Kept> = Mutex::new(Kept { pass: None, between: [None, None] });

fn create_scratch(device: &ID3D12Device, [width, height]: [u32; 2], format: DXGI_FORMAT) -> Result<ID3D12Resource, String> {
    let device10: ID3D12Device10 = device
        .cast()
        .map_err(|e| format!("fog_even ID3D12Device10 unavailable: {e}"))?;
    let desc = D3D12_RESOURCE_DESC1 {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: u64::from(width),
        Height: height,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        ..Default::default()
    };
    let props = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let mut out: Option<ID3D12Resource> = None;
    // SAFETY: valid creation parameters on live device10.
    unsafe {
        device10
            .CreateCommittedResource3(&props, D3D12_HEAP_FLAG_NONE, &desc, D3D12_BARRIER_LAYOUT_COMMON, None, None, None, &mut out)
            .map_err(|e| format!("fog_even CreateCommittedResource3: {e}"))?;
    }
    let tex = out.ok_or_else(|| "fog_even scratch texture null".to_owned())?;
    crate::hostmem::committed(crate::hostmem::Pool::Textures, &props, &tex);
    Ok(tex)
}

fn tex_barrier(res: &ID3D12Resource, sync: [u32; 2], access: [u32; 2], layout: [u32; 2]) -> Texture {
    whole_transition(res, sync, access, layout)
}

fn depth_srv_format(fmt: DXGI_FORMAT) -> Option<DXGI_FORMAT> {
    match fmt {
        DXGI_FORMAT_R32_TYPELESS | DXGI_FORMAT_R32_FLOAT | DXGI_FORMAT_D32_FLOAT => Some(DXGI_FORMAT_R32_FLOAT),
        DXGI_FORMAT_R32G8X24_TYPELESS | DXGI_FORMAT_D32_FLOAT_S8X24_UINT => Some(DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS),
        _ => None,
    }
}

fn plain_2d(desc: &D3D12_RESOURCE_DESC) -> bool {
    desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
        && desc.Width > 0
        && desc.Height > 0
        && desc.DepthOrArraySize == 1
        && desc.SampleDesc.Count == 1
        && !desc.Flags.contains(D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE)
}

fn fits(
    light: &D3D12_RESOURCE_DESC,
    clear: &D3D12_RESOURCE_DESC,
    depth: &D3D12_RESOURCE_DESC,
) -> Result<([u32; 2], DXGI_FORMAT), String> {
    if !(plain_2d(light) && plain_2d(clear) && plain_2d(depth)) {
        return Err("non-plain 2D fog texture".to_owned());
    }
    let size = [u32::try_from(light.Width).map_err(|_| "fog width overflow")?, light.Height];
    let clear_size = [u32::try_from(clear.Width).map_err(|_| "clear width overflow")?, clear.Height];
    let depth_size = [u32::try_from(depth.Width).map_err(|_| "depth width overflow")?, depth.Height];
    if clear_size != size || depth_size != size {
        return Err(format!("size mismatch light={size:?} clear={clear_size:?} depth={depth_size:?}"));
    }
    if !light.Flags.contains(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS)
        || !clear.Flags.contains(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS)
    {
        return Err("fog light/clear missing ALLOW_UNORDERED_ACCESS".to_owned());
    }
    if !matches!(light.Format, DXGI_FORMAT_R32_TYPELESS | DXGI_FORMAT_R32_UINT)
        || !matches!(clear.Format, DXGI_FORMAT_R10G10B10A2_TYPELESS | DXGI_FORMAT_R10G10B10A2_UNORM)
    {
        return Err(format!(
            "unexpected fog formats light={} clear={} depth={}",
            light.Format.0, clear.Format.0, depth.Format.0
        ));
    }
    let depth_fmt = depth_srv_format(depth.Format)
        .ok_or_else(|| format!("unexpected fog depth format {}", depth.Format.0))?;
    Ok((size, depth_fmt))
}

/// Runs the 2-pass spatial fog smoothing filter directly after a title fog
/// reconstruction dispatch. Returns `true` if foreign compute commands were
/// recorded on `list` (so the caller must invoke `after_foreign(list)`).
pub(crate) fn smooth(list: &HostList, bound: Bound) -> bool {
    static SAID: AtomicU8 = AtomicU8::new(0);
    match record(list, bound) {
        Ok(size) => {
            if SAID.fetch_or(1, Relaxed) & 1 == 0 {
                tracing::info!(width = size[0], height = size[1], "fog_even: spatial fog smoothing active (LARP_FOG_SMOOTHING=1)");
            }
            true
        }
        Err(why) => {
            if SAID.fetch_or(2, Relaxed) & 2 == 0 {
                tracing::warn!("fog_even: skipped ({why}; said once)");
            }
            false
        }
    }
}

fn record(list: &HostList, bound: Bound) -> Result<[u32; 2], String> {
    let Some(host) = crate::host::host() else {
        return Err("host device unavailable".to_owned());
    };
    let resolve = |res: usize| {
        let ptr = res as crate::object::This;
        if ptr.is_null() {
            return Err("texture released");
        }
        if crate::resource::alias_of(ptr).is_some() {
            return Err("aliased texture");
        }
        crate::resource::host_copy_made(ptr).ok_or("no host copy")
    };
    let light = resolve(bound.light)?;
    let clear = resolve(bound.clear)?;
    let depth = resolve(bound.depth)?;
    // SAFETY: live D3D12 resources.
    let (light_desc, clear_desc, depth_desc) = unsafe {
        (light.texture.GetDesc(), clear.texture.GetDesc(), depth.texture.GetDesc())
    };
    let (size, depth_fmt) = fits(&light_desc, &clear_desc, &depth_desc)?;

    let q = usize::from(list.is_compute());
    let mut kept = KEPT.lock().unwrap_or_else(|e| e.into_inner());
    let kept = &mut *kept;
    if kept.between[q].as_ref().is_some_and(|b| b.size != size) {
        kept.between[q] = None;
    }
    if kept.between[q].is_none() {
        let a = create_scratch(&host.device, size, FORMATS[0])?;
        let b = create_scratch(&host.device, size, FORMATS[1])?;
        kept.between[q] = Some(Between { size, textures: [a, b] });
    }
    if kept.pass.is_none() {
        kept.pass = Some(Pass::new(&host.device)?);
    }
    let (Some(pass), Some(between)) = (&mut kept.pass, &kept.between[q]) else {
        return Err("fog_even state missing".to_owned());
    };

    list.keep(&light.texture);
    list.keep(&clear.texture);
    list.keep(&depth.texture);
    list.keep(&between.textures[0]);
    list.keep(&between.textures[1]);

    let groups = [size[0].div_ceil(8), size[1].div_ceil(8)];
    let cs = SYNC_COMPUTE_SHADING;
    let uav_to_srv = ([cs, cs], [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE], [LAYOUT_UNORDERED_ACCESS, LAYOUT_SHADER_RESOURCE]);
    let srv_to_uav = ([cs, cs], [ACCESS_SHADER_RESOURCE, ACCESS_UNORDERED_ACCESS], [LAYOUT_SHADER_RESOURCE, LAYOUT_UNORDERED_ACCESS]);
    let home_to_uav = ([SYNC_ALL, cs], [ACCESS_COMMON, ACCESS_UNORDERED_ACCESS], [LAYOUT_COMMON, LAYOUT_UNORDERED_ACCESS]);
    let srv_to_home = ([cs, SYNC_ALL], [ACCESS_SHADER_RESOURCE, ACCESS_COMMON], [LAYOUT_SHADER_RESOURCE, LAYOUT_COMMON]);

    // Pass 1 (horizontal): read title light/clear/depth, write scratch between[0..2].
    // Title's fog reconstruction just wrote light & clear in UNORDERED_ACCESS;
    // depth is already in a shader-readable layout from that same dispatch.
    record_textures(list.list(), &[
        tex_barrier(&light.texture, uav_to_srv.0, uav_to_srv.1, uav_to_srv.2),
        tex_barrier(&clear.texture, uav_to_srv.0, uav_to_srv.1, uav_to_srv.2),
        tex_barrier(&between.textures[0], home_to_uav.0, home_to_uav.1, home_to_uav.2),
        tex_barrier(&between.textures[1], home_to_uav.0, home_to_uav.1, home_to_uav.2),
    ]);
    pass.dispatch(
        &host.device,
        list,
        [1, 0],
        [
            (&light.texture, FORMATS[0]),
            (&clear.texture, FORMATS[1]),
            (&depth.texture, depth_fmt),
        ],
        [
            (&between.textures[0], FORMATS[0]),
            (&between.textures[1], FORMATS[1]),
        ],
        groups,
    );

    // Pass 2 (vertical): read scratch between[0..2] + depth, write back to title light/clear.
    record_textures(list.list(), &[
        tex_barrier(&between.textures[0], uav_to_srv.0, uav_to_srv.1, uav_to_srv.2),
        tex_barrier(&between.textures[1], uav_to_srv.0, uav_to_srv.1, uav_to_srv.2),
        tex_barrier(&light.texture, srv_to_uav.0, srv_to_uav.1, srv_to_uav.2),
        tex_barrier(&clear.texture, srv_to_uav.0, srv_to_uav.1, srv_to_uav.2),
    ]);
    pass.dispatch(
        &host.device,
        list,
        [0, 1],
        [
            (&between.textures[0], FORMATS[0]),
            (&between.textures[1], FORMATS[1]),
            (&depth.texture, depth_fmt),
        ],
        [
            (&light.texture, FORMATS[0]),
            (&clear.texture, FORMATS[1]),
        ],
        groups,
    );

    // Return our scratch textures to COMMON. Title light & clear stay in
    // UNORDERED_ACCESS, matching the exact layout the title's pass left them in.
    record_textures(list.list(), &[
        tex_barrier(&between.textures[0], srv_to_home.0, srv_to_home.1, srv_to_home.2),
        tex_barrier(&between.textures[1], srv_to_home.0, srv_to_home.1, srv_to_home.2),
    ]);
    Ok(size)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opt_in_default_off_and_enable_tokens() {
        assert!(!parse_enabled(None));
        assert!(!parse_enabled(Some("0")));
        assert!(!parse_enabled(Some("off")));
        assert!(!parse_enabled(Some("FALSE")));
        assert!(parse_enabled(Some("1")));
        assert!(parse_enabled(Some("true")));
        assert!(parse_enabled(Some("ON")));
        assert!(parse_enabled(Some(" yes ")));
    }

    #[test]
    #[ignore = "requires a D3D12 device"]
    fn fog_even_pso_and_scratch_create_on_hardware() {
        let host = crate::host::host().expect("host D3D12 device unavailable");
        let _pass = Pass::new(&host.device).expect("Pass::new failed on hardware");
        let _a = create_scratch(&host.device, [640, 360], FORMATS[0]).expect("scratch[0] failed");
        let _b = create_scratch(&host.device, [640, 360], FORMATS[1]).expect("scratch[1] failed");
    }

    #[test]
    fn matches_all_three_fog_reconstruct_programs() {
        assert_eq!(moved_for("db967f7b25eba39a"), Some(0));
        assert_eq!(moved_for("e1a4af1d3785a7ab"), Some(0));
        assert_eq!(moved_for("982f3cccd5c04294"), Some(1));
        assert_eq!(moved_for("0000000000000000"), None);
        assert_eq!(table_dwords(0), (112, 168, 192));
        assert_eq!(table_dwords(1), (120, 176, 200));
    }

    #[test]
    fn fits_accepts_typeless_and_concrete_fog_formats() {
        let mk = |fmt, flags| D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 640,
            Height: 360,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: fmt,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Flags: flags,
            ..Default::default()
        };
        let uav = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
        let light = mk(DXGI_FORMAT_R32_TYPELESS, uav);
        let clear = mk(DXGI_FORMAT_R10G10B10A2_TYPELESS, uav);
        let depth = mk(DXGI_FORMAT_R32_TYPELESS, D3D12_RESOURCE_FLAG_NONE);
        assert_eq!(fits(&light, &clear, &depth).unwrap(), ([640, 360], DXGI_FORMAT_R32_FLOAT));
        let bad = mk(DXGI_FORMAT_R8G8B8A8_UNORM, uav);
        assert!(fits(&bad, &clear, &depth).is_err());
    }
}
