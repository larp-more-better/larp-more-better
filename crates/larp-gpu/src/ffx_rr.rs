//! AMD FidelityFX Ray Regeneration (`amd_fidelityfx_denoiser_dx12.dll`) on D3D12.
//!
//! Ported from PengVIn's AMD Ray Regeneration pipeline:
//! - Intercepts the title's RT Reflections (`0xffe0_c0cb`) and Distant Shadows (`0x3a87_e43f`) passes.
//! - Packs the title's G-buffer + ray guides into FidelityFX Denoiser inputs via HLSL compute shaders.
//! - Dispatches `amd_fidelityfx_denoiser_dx12.dll` (`ffxCreateContext` / `ffxDispatch` / `ffxDestroyContext`)
//!   directly on the host D3D12 command list.
//! - Composes the denoised signal back into the title's radiance / shadow UAV in-place.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

use crate::descriptor::View;
use crate::ffx::{self, CreateContextDescDenoiser, DenoiserSignal, Dimensions2D, DispatchDescDenoiser,
    DispatchDescDenoiserAmbientOcclusion, DispatchDescDenoiserIndirectDiffuse,
    DispatchDescDenoiserIndirectSpecular, FloatBounds, FloatCoords2D, FloatCoords3D, Header};
use crate::host::{HostList, transition};
use crate::object::This;

pub const REFLECTIONS: u32 = 0xffe0_c0cb;
pub const DIFFUSE: u32 = 0x845c_3237;
pub const DISTANT_SHADOWS: u32 = 0x3a87_e43f;

const HLSL: &str = include_str!("ffx_rr.hlsl");
const FRAME_JITTER: u64 = 2;
const HEAP_SLOTS: u32 = 8192;
const SLOTS_PER_PASS: u32 = 16;

static LIVE_INIT: OnceLock<()> = OnceLock::new();
static LIVE_ENABLED: AtomicBool = AtomicBool::new(false);

/// Whether AMD Ray Regeneration is currently enabled (live-toggleable from F10).
pub fn enabled() -> bool {
    LIVE_INIT.get_or_init(|| {
        let on = std::env::var("LARP_AMD_RR")
            .ok()
            .is_some_and(|v| matches!(v.trim(), "1" | "on" | "true" | "yes" | "ON" | "TRUE"));
        LIVE_ENABLED.store(on, Ordering::Relaxed);
    });
    LIVE_ENABLED.load(Ordering::Relaxed)
}

/// Live toggle from the F10 in-game Graphics menu (takes effect on the very next frame).
pub fn set_enabled(on: bool) {
    let _ = enabled();
    let prev = LIVE_ENABLED.swap(on, Ordering::Relaxed);
    if prev != on {
        tracing::info!(on, "AMD Ray Regeneration: toggled live from F10");
        if let Ok(mut state) = STATE.lock() {
            if let Some(c) = state.reflections.as_mut() {
                c.previous = None;
            }
            if let Some(c) = state.diffuse.as_mut() {
                c.previous = None;
            }
            if let Some(c) = state.shadows.as_mut() {
                c.previous = None;
            }
        }
    }
}

/// FNV-1a 32-bit hash matching PengVIn's `program_id(code)`.
pub fn program_id(code: &[u8]) -> u32 {
    code.iter()
        .fold(0x811c_9dc5u32, |h, &b| (h ^ u32::from(b)).wrapping_mul(0x0100_0193))
}

/// Returns `Some(REFLECTIONS)` or `Some(DISTANT_SHADOWS)` if this DXBC container holds one of the
/// target RDNA2 compute shaders for AMD Ray Regeneration.
/// Always tags regardless of initial `enabled()` so live F10 toggle ON works without restart.
pub fn tag_container(container: &[u8]) -> Option<u32> {
    if let Some(name) = crate::cullfirst::program_name(container) {
        let short = name.rsplit(':').next().unwrap_or(name);
        if short.starts_with("CS_SpatialFilter_Std_") || short.starts_with("CS_SpatialFilter_be0b86ce") {
            tracing::info!(shader = short, "AMD Ray Regeneration: tagged Reflections compute shader");
            return Some(REFLECTIONS);
        }
        if short.starts_with("CS_TemporalResolve1_Opaque") || short.starts_with("CS_TemporalResolveOpaque") {
            tracing::info!(shader = short, "AMD Ray Regeneration: tagged Diffuse GI compute shader");
            return Some(DIFFUSE);
        }
        if short.starts_with("CS_RTDistantShadowTrace") {
            tracing::info!(shader = short, "AMD Ray Regeneration: tagged Distant Shadows compute shader");
            return Some(DISTANT_SHADOWS);
        }
    }
    None
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Signal {
    Reflections,
    Diffuse,
    Shadows,
}

#[derive(Clone, Copy)]
struct Camera {
    number: u64,
    basis: [[f32; 3]; 4], // [position, up, right, forward]
    scale: [f32; 2],
    near: f32,
    far: f32,
    jitter: [f32; 2],
}

fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn follows(last: u64, next: u64) -> bool {
    next.checked_sub(last).is_some_and(|gap| gap <= FRAME_JITTER)
}

fn read_cb_words<const N: usize>(view: Option<View>) -> Option<[u32; N]> {
    let view = view?;
    let (address, size) = match &view {
        View::Constant(addr, sz) => (*addr, u64::from(*sz)),
        other => crate::descriptor::host::buffer_range(other)?,
    };
    let byte_len = N * 4;
    let addr = usize::try_from(address).ok()?;
    addr.checked_add(byte_len)?;
    if addr == 0 || size < byte_len as u64 || crate::regions::touches_taken(addr, byte_len) {
        return None;
    }
    let mut bytes = vec![0u8; byte_len];
    if !crate::host::read_into(addr as *const u8, &mut bytes) {
        return None;
    }
    let mut out = [0u32; N];
    for (i, chunk) in bytes.chunks_exact(4).enumerate() {
        out[i] = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
    }
    Some(out)
}

fn bound_texture_fmt(
    view: Option<View>,
    expected_size: [u32; 2],
    expected_fmt: Option<DXGI_FORMAT>,
    need_uav: bool,
) -> Option<ID3D12Resource> {
    let view = view?;
    let title = match view {
        View::Shader(r, _) | View::Unordered(r, _, _) => r as This,
        _ => return None,
    };
    let copy = crate::resource::host_copy(title)?;
    let desc = unsafe { copy.texture.GetDesc() };
    if desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
        || desc.Width as u32 != expected_size[0]
        || desc.Height != expected_size[1]
        || desc.SampleDesc.Count != 1
        || desc.DepthOrArraySize != 1
    {
        return None;
    }
    if need_uav && !desc.Flags.contains(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS) {
        return None;
    }
    if let Some(fmt) = expected_fmt {
        let actual = srv_format_for(desc.Format);
        if desc.Format != fmt && actual != fmt {
            return None;
        }
    }
    Some(copy.texture.clone())
}

fn find_slot_tex(
    lookup: crate::rrraw::Lookup<'_>,
    preferred: u64,
    expected_size: [u32; 2],
    expected_fmt: DXGI_FORMAT,
    need_uav: bool,
) -> Option<ID3D12Resource> {
    if let Some(t) = bound_texture_fmt(lookup(1, preferred * 8), expected_size, Some(expected_fmt), need_uav) {
        return Some(t);
    }
    for s in 0u64..14 {
        if s == preferred {
            continue;
        }
        if let Some(t) = bound_texture_fmt(lookup(1, s * 8), expected_size, Some(expected_fmt), need_uav) {
            return Some(t);
        }
    }
    None
}

fn dump_pass_slots_once(lookup: crate::rrraw::Lookup<'_>, signal: Signal) {
    static DUMPED_REFL: AtomicBool = AtomicBool::new(false);
    static DUMPED_DIFF: AtomicBool = AtomicBool::new(false);
    static DUMPED_SHAD: AtomicBool = AtomicBool::new(false);
    let flag = match signal {
        Signal::Reflections => &DUMPED_REFL,
        Signal::Diffuse => &DUMPED_DIFF,
        Signal::Shadows => &DUMPED_SHAD,
    };
    if flag.swap(true, Ordering::Relaxed) {
        return;
    }
    let mut parts = Vec::new();
    for s in 0u64..29 {
        if let Some(view) = lookup(1, s * 8) {
            match view {
                View::Shader(r, _) | View::Unordered(r, _, _) => {
                    let is_uav_view = matches!(view, View::Unordered(..));
                    if let Some(copy) = crate::resource::host_copy(r as This) {
                        let d = unsafe { copy.texture.GetDesc() };
                        let has_uav = d.Flags.contains(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
                        parts.push(format!(
                            "s{s}:{}({:?} {}x{} uav={})",
                            if is_uav_view { "U" } else { "S" },
                            d.Format.0,
                            d.Width,
                            d.Height,
                            has_uav as u8
                        ));
                    }
                }
                View::Constant(_, sz) => parts.push(format!("s{s}:CB({sz})")),
                _ => {}
            }
        }
    }
    tracing::debug!(?signal, slots = %parts.join(" "), "AMD Ray Regeneration: pass table snapshot");
}

fn view_to_world(basis: &[[f32; 3]; 4]) -> [[f32; 4]; 4] {
    let [pos, up, right, forward] = *basis;
    [
        [right[0], right[1], right[2], 0.0],
        [up[0], up[1], up[2], 0.0],
        [forward[0], forward[1], forward[2], 0.0],
        [pos[0], pos[1], pos[2], 1.0],
    ]
}

fn invert_rigid(m: &[[f32; 4]; 4]) -> [[f32; 4]; 4] {
    let mut inv = [[0.0f32; 4]; 4];
    for r in 0..3 {
        for c in 0..3 {
            inv[r][c] = m[c][r];
        }
    }
    let t = [m[3][0], m[3][1], m[3][2]];
    for c in 0..3 {
        inv[3][c] = -(t[0] * inv[0][c] + t[1] * inv[1][c] + t[2] * inv[2][c]);
    }
    inv[3][3] = 1.0;
    inv
}

fn view_to_clip(fov_y: f32, aspect: f32, near: f32, far: f32) -> [[f32; 4]; 4] {
    let f = 1.0 / (0.5 * fov_y).tan();
    // Reverse-Z infinite/finite left-handed projection matching PengVIn's dlssg::view_to_clip(..., true, false).
    let a = near / (far - near);
    let b = (far * near) / (far - near);
    [
        [f / aspect, 0.0, 0.0, 0.0],
        [0.0, f, 0.0, 0.0],
        [0.0, 0.0, -a, 1.0],
        [0.0, 0.0, b, 0.0],
    ]
}

struct Pipelines {
    root_sig: ID3D12RootSignature,
    prepare_refl: ID3D12PipelineState,
    compose_refl: ID3D12PipelineState,
    prepare_diff: ID3D12PipelineState,
    compose_diff: ID3D12PipelineState,
    prepare_shad: ID3D12PipelineState,
    compose_shad: ID3D12PipelineState,
    heap: ID3D12DescriptorHeap,
    desc_size: u32,
    cursor: u32,
}

unsafe impl Send for Pipelines {}

impl Pipelines {
    fn create(device: &ID3D12Device) -> Result<Self, String> {
        let srv_range = D3D12_DESCRIPTOR_RANGE {
            RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
            NumDescriptors: 7,
            BaseShaderRegister: 0,
            RegisterSpace: 0,
            OffsetInDescriptorsFromTableStart: 0,
        };
        let uav_range = D3D12_DESCRIPTOR_RANGE {
            RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_UAV,
            NumDescriptors: 5,
            BaseShaderRegister: 0,
            RegisterSpace: 0,
            OffsetInDescriptorsFromTableStart: 0,
        };
        let params = [
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    Constants: D3D12_ROOT_CONSTANTS {
                        ShaderRegister: 0,
                        RegisterSpace: 0,
                        Num32BitValues: 8,
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                        NumDescriptorRanges: 1,
                        pDescriptorRanges: &srv_range,
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                        NumDescriptorRanges: 1,
                        pDescriptorRanges: &uav_range,
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
        ];
        let desc = D3D12_ROOT_SIGNATURE_DESC {
            NumParameters: params.len() as u32,
            pParameters: params.as_ptr(),
            NumStaticSamplers: 0,
            pStaticSamplers: std::ptr::null(),
            Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
        };
        let mut blob = None;
        let mut err = None;
        unsafe {
            D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, Some(&mut err))
                .map_err(|e| format!("D3D12SerializeRootSignature: {e}"))?;
        }
        let blob = blob.ok_or("missing serialized root signature")?;
        let slice = unsafe { std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize()) };
        let root_sig: ID3D12RootSignature = unsafe { device.CreateRootSignature(0, slice) }
            .map_err(|e| format!("CreateRootSignature: {e}"))?;

        let make_pso = |entry: windows::core::PCSTR, label: &str| -> Result<ID3D12PipelineState, String> {
            let bc = crate::host::compile(HLSL, entry, windows::core::s!("cs_5_0"))
                .map_err(|e| format!("D3DCompile({label}): {e}"))?;
            let pso_desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::ManuallyDrop::new(Some(root_sig.clone())),
                CS: D3D12_SHADER_BYTECODE {
                    pShaderBytecode: bc.as_ptr().cast(),
                    BytecodeLength: bc.len(),
                },
                NodeMask: 0,
                CachedPSO: D3D12_CACHED_PIPELINE_STATE::default(),
                Flags: D3D12_PIPELINE_STATE_FLAG_NONE,
            };
            let pso = unsafe { device.CreateComputePipelineState(&pso_desc) }
                .map_err(|e| format!("CreateComputePipelineState({label}): {e}"))?;
            std::mem::ManuallyDrop::into_inner(pso_desc.pRootSignature);
            Ok(pso)
        };

        let prepare_refl = make_pso(windows::core::s!("prepare_reflections"), "prepare_reflections")?;
        let compose_refl = make_pso(windows::core::s!("compose_reflections"), "compose_reflections")?;
        let prepare_diff = make_pso(windows::core::s!("prepare_diffuse"), "prepare_diffuse")?;
        let compose_diff = make_pso(windows::core::s!("compose_diffuse"), "compose_diffuse")?;
        let prepare_shad = make_pso(windows::core::s!("prepare_shadows"), "prepare_shadows")?;
        let compose_shad = make_pso(windows::core::s!("compose_shadows"), "compose_shadows")?;

        let heap: ID3D12DescriptorHeap = unsafe {
            device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                NumDescriptors: HEAP_SLOTS,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                NodeMask: 0,
            })
        }
        .map_err(|e| format!("CreateDescriptorHeap: {e}"))?;
        let desc_size = unsafe { device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) };

        Ok(Self {
            root_sig,
            prepare_refl,
            compose_refl,
            prepare_diff,
            compose_diff,
            prepare_shad,
            compose_shad,
            heap,
            desc_size,
            cursor: 0,
        })
    }

    fn alloc_block(&mut self) -> u32 {
        if self.cursor + SLOTS_PER_PASS > HEAP_SLOTS {
            self.cursor = 0;
        }
        let base = self.cursor;
        self.cursor += SLOTS_PER_PASS;
        base
    }

    fn cpu_handle(&self, slot: u32) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        let mut h = unsafe { self.heap.GetCPUDescriptorHandleForHeapStart() };
        h.ptr += (slot as usize) * (self.desc_size as usize);
        h
    }

    fn gpu_handle(&self, slot: u32) -> D3D12_GPU_DESCRIPTOR_HANDLE {
        let mut h = unsafe { self.heap.GetGPUDescriptorHandleForHeapStart() };
        h.ptr += u64::from(slot) * u64::from(self.desc_size);
        h
    }
}

fn create_uav_texture(device: &ID3D12Device, size: [u32; 2], format: DXGI_FORMAT) -> Result<ID3D12Resource, String> {
    let heap_props = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_DEFAULT,
        CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_UNKNOWN,
        MemoryPoolPreference: D3D12_MEMORY_POOL_UNKNOWN,
        CreationNodeMask: 1,
        VisibleNodeMask: 1,
    };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Alignment: 0,
        Width: u64::from(size[0]),
        Height: size[1],
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
    };
    let mut res: Option<ID3D12Resource> = None;
    unsafe {
        device
            .CreateCommittedResource(
                &heap_props,
                D3D12_HEAP_FLAG_NONE,
                &desc,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                None,
                &mut res,
            )
            .map_err(|e| format!("CreateCommittedResource({format:?}): {e}"))?;
    }
    res.ok_or_else(|| "CreateCommittedResource returned None".to_owned())
}

fn srv_format_for(fmt: DXGI_FORMAT) -> DXGI_FORMAT {
    match fmt {
        DXGI_FORMAT_D32_FLOAT | DXGI_FORMAT_R32_TYPELESS => DXGI_FORMAT_R32_FLOAT,
        DXGI_FORMAT_D16_UNORM | DXGI_FORMAT_R16_TYPELESS => DXGI_FORMAT_R16_UNORM,
        DXGI_FORMAT_D24_UNORM_S8_UINT | DXGI_FORMAT_R24G8_TYPELESS => DXGI_FORMAT_R24_UNORM_X8_TYPELESS,
        DXGI_FORMAT_R32G8X24_TYPELESS | DXGI_FORMAT_D32_FLOAT_S8X24_UINT => DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS,
        DXGI_FORMAT_R16G16B16A16_TYPELESS => DXGI_FORMAT_R16G16B16A16_FLOAT,
        DXGI_FORMAT_R16G16_TYPELESS => DXGI_FORMAT_R16G16_FLOAT,
        DXGI_FORMAT_R8G8B8A8_TYPELESS => DXGI_FORMAT_R8G8B8A8_UNORM,
        DXGI_FORMAT_R11G11B10_FLOAT => DXGI_FORMAT_R11G11B10_FLOAT,
        other => other,
    }
}

fn write_srv(device: &ID3D12Device, dst: D3D12_CPU_DESCRIPTOR_HANDLE, res: &ID3D12Resource, format_override: Option<DXGI_FORMAT>) {
    let raw_fmt = unsafe { res.GetDesc() }.Format;
    let fmt = format_override.unwrap_or_else(|| srv_format_for(raw_fmt));
    let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: fmt,
        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_SRV {
                MostDetailedMip: 0,
                MipLevels: 1,
                PlaneSlice: 0,
                ResourceMinLODClamp: 0.0,
            },
        },
    };
    unsafe { device.CreateShaderResourceView(res, Some(&desc), dst) };
}

fn write_uav(device: &ID3D12Device, dst: D3D12_CPU_DESCRIPTOR_HANDLE, res: &ID3D12Resource, format_override: Option<DXGI_FORMAT>) {
    let raw_fmt = unsafe { res.GetDesc() }.Format;
    let fmt = format_override.unwrap_or(raw_fmt);
    let desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
        Format: fmt,
        ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
        Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_UAV { MipSlice: 0, PlaneSlice: 0 },
        },
    };
    unsafe { device.CreateUnorderedAccessView(res, None, Some(&desc), dst) };
}

struct DenoiserContext {
    size: [u32; 2],
    ctx: ffx::Context,
    depth: ID3D12Resource,
    motion: ID3D12Resource,
    normals: ID3D12Resource,
    albedo: ID3D12Resource,
    noisy: ID3D12Resource,
    filtered: ID3D12Resource,
    frame_index: u32,
    previous: Option<Camera>,
}

unsafe impl Send for DenoiserContext {}

impl Drop for DenoiserContext {
    fn drop(&mut self) {
        if !self.ctx.is_null()
            && let Some(api) = ffx::denoiser_api()
        {
            unsafe { (api.destroy)(&mut self.ctx, std::ptr::null()) };
        }
    }
}

impl DenoiserContext {
    fn create(device: &ID3D12Device, size: [u32; 2], signal: Signal) -> Result<Self, String> {
        let api = ffx::denoiser_api().ok_or("FidelityFX Denoiser API not loaded")?;
        let mut backend = ffx::backend().ok_or("no host D3D12 device")?;
        let signal_flags = match signal {
            Signal::Reflections => ffx::DENOISER_SIGNAL_INDIRECT_SPECULAR,
            Signal::Diffuse => ffx::DENOISER_SIGNAL_INDIRECT_DIFFUSE,
            Signal::Shadows => ffx::DENOISER_SIGNAL_AMBIENT_OCCLUSION,
        };
        let denoise_size = match signal {
            Signal::Diffuse => [(size[0] + 1) / 2, (size[1] + 1) / 2],
            _ => size,
        };
        let mut desc = CreateContextDescDenoiser {
            header: Header { kind: ffx::CREATE_DENOISER, next: &mut backend.header },
            version: ffx::DENOISER_VERSION,
            max_render_size: Dimensions2D { width: denoise_size[0], height: denoise_size[1] },
            signal_flags,
            checkerboard_signal_flags: 0,
            flags: 0,
        };
        let mut ctx: ffx::Context = std::ptr::null_mut();
        let rc = unsafe { (api.create)(&mut ctx, &mut desc.header, std::ptr::null()) };
        if rc != ffx::OK || ctx.is_null() {
            return Err(format!("ffxCreateContext(Denoiser, {signal:?}) failed: rc={rc}"));
        }

        let depth = create_uav_texture(device, denoise_size, DXGI_FORMAT_R32_FLOAT)?;
        let motion = create_uav_texture(device, denoise_size, DXGI_FORMAT_R16G16B16A16_FLOAT)?;
        let normals = create_uav_texture(device, denoise_size, DXGI_FORMAT_R16G16B16A16_FLOAT)?;
        let albedo = match signal {
            Signal::Shadows => normals.clone(),
            Signal::Reflections | Signal::Diffuse => create_uav_texture(device, denoise_size, DXGI_FORMAT_R16G16B16A16_FLOAT)?,
        };
        let sig_fmt = match signal {
            Signal::Shadows => DXGI_FORMAT_R16_FLOAT,
            Signal::Reflections | Signal::Diffuse => DXGI_FORMAT_R16G16B16A16_FLOAT,
        };
        let noisy = create_uav_texture(device, denoise_size, sig_fmt)?;
        let filtered = create_uav_texture(device, denoise_size, sig_fmt)?;

        tracing::info!(?size, ?denoise_size, ?signal, "AMD Ray Regeneration: created FidelityFX Denoiser context");
        Ok(Self {
            size,
            ctx,
            depth,
            motion,
            normals,
            albedo,
            noisy,
            filtered,
            frame_index: 0,
            previous: None,
        })
    }
}

struct State {
    failed: bool,
    pipelines: Option<Pipelines>,
    reflections: Option<DenoiserContext>,
    diffuse: Option<DenoiserContext>,
    shadows: Option<DenoiserContext>,
}

static STATE: Mutex<State> = Mutex::new(State {
    failed: false,
    pipelines: None,
    reflections: None,
    diffuse: None,
    shadows: None,
});

fn ensure_ready(state: &mut State, device: &ID3D12Device) -> Result<(), String> {
    if state.failed {
        return Err("disabled after earlier error".to_owned());
    }
    if ffx::denoiser_api().is_none() {
        match ffx::prepare_denoiser() {
            Ok(msg) => tracing::info!("{msg}"),
            Err(e) => {
                tracing::warn!("AMD Ray Regeneration unavailable: {e}");
                state.failed = true;
                return Err(e);
            }
        }
    }
    if state.pipelines.is_none() {
        match Pipelines::create(device) {
            Ok(p) => state.pipelines = Some(p),
            Err(e) => {
                tracing::warn!("AMD Ray Regeneration pipeline init failed: {e}");
                state.failed = true;
                return Err(e);
            }
        }
    }
    Ok(())
}

fn read_camera(lookup: crate::rrraw::Lookup<'_>, signal: Signal) -> Option<([u32; 2], [u32; 2], Camera)> {
    let (proj_slot, view_slot, pos_slot) = match signal {
        Signal::Reflections => (1u64, 11u64, 11u64),
        Signal::Diffuse => (0u64, 27u64, 27u64),
        Signal::Shadows => (4u64, 12u64, 13u64),
    };
    let cb = read_cb_words::<19>(lookup(1, proj_slot * 8))?.map(f32::from_bits);
    let [w, h] = [cb[17] as u32, cb[18] as u32];
    if cb[17] != w as f32
        || cb[18] != h as f32
        || w == 0
        || h == 0
        || !w.is_multiple_of(2)
        || !h.is_multiple_of(2)
        || !cb[0..=14].iter().all(|v| v.is_finite())
        || !(cb[0] > 0.0 && cb[1] > 0.0 && cb[13] > 0.0 && cb[14] > cb[13])
    {
        return None;
    }
    let size = [w / 2, h / 2];
    let full = [w, h];
    let view = read_cb_words::<12>(lookup(1, view_slot * 8))?.map(f32::from_bits);
    if !view.iter().all(|x| x.is_finite()) {
        return None;
    }
    let right = [view[0], view[4], view[8]];
    let up = [view[1], view[5], view[9]];
    let forward = [-view[2], -view[6], -view[10]];
    // The 480-byte camera CB stores negated world-space eye position at words 48..50.
    let position = if let Some(p52) = read_cb_words::<52>(lookup(1, pos_slot * 8)) {
        let p = [f32::from_bits(p52[48]), f32::from_bits(p52[49]), f32::from_bits(p52[50])];
        if p.iter().all(|x| x.is_finite()) {
            [-p[0], -p[1], -p[2]]
        } else {
            return None;
        }
    } else {
        let tx = view[3];
        let ty = view[7];
        let tz = view[11];
        [
            -(right[0] * tx + up[0] * ty - forward[0] * tz),
            -(right[1] * tx + up[1] * ty - forward[1] * tz),
            -(right[2] * tx + up[2] * ty - forward[2] * tz),
        ]
    };
    let ray = [cb[6], cb[9], cb[12]];
    let jitter = [
        -dot(ray, right) * size[0] as f32 * 0.5 / cb[0],
        dot(ray, up) * size[1] as f32 * 0.5 / cb[1],
    ];
    if !jitter.iter().all(|j| j.is_finite()) {
        return None;
    }
    let camera = Camera {
        number: crate::frame::current(),
        basis: [position, up, right, forward],
        scale: [cb[0], cb[1]],
        near: cb[13],
        far: cb[14],
        jitter,
    };
    Some((size, full, camera))
}

fn enhanced_tex_barrier(
    list7: &ID3D12GraphicsCommandList7,
    res: &ID3D12Resource,
    access_before: D3D12_BARRIER_ACCESS,
    access_after: D3D12_BARRIER_ACCESS,
    layout_before: D3D12_BARRIER_LAYOUT,
    layout_after: D3D12_BARRIER_LAYOUT,
) {
    let tb = D3D12_TEXTURE_BARRIER {
        SyncBefore: D3D12_BARRIER_SYNC_COMPUTE_SHADING,
        SyncAfter: D3D12_BARRIER_SYNC_COMPUTE_SHADING,
        AccessBefore: access_before,
        AccessAfter: access_after,
        LayoutBefore: layout_before,
        LayoutAfter: layout_after,
        pResource: std::mem::ManuallyDrop::new(Some(res.clone())),
        Subresources: D3D12_BARRIER_SUBRESOURCE_RANGE {
            IndexOrFirstMipLevel: 0xffff_ffff,
            NumMipLevels: 0,
            FirstArraySlice: 0,
            NumArraySlices: 0,
            FirstPlane: 0,
            NumPlanes: 0,
        },
        Flags: D3D12_TEXTURE_BARRIER_FLAG_NONE,
    };
    let group = D3D12_BARRIER_GROUP {
        Type: D3D12_BARRIER_TYPE_TEXTURE,
        NumBarriers: 1,
        Anonymous: D3D12_BARRIER_GROUP_0 { pTextureBarriers: &tb },
    };
    unsafe { list7.Barrier(&[group]) };
    let _ = std::mem::ManuallyDrop::into_inner(tb.pResource);
}

fn dispatch_signal(
    list: &HostList,
    lookup: crate::rrraw::Lookup<'_>,
    signal: Signal,
) -> bool {
    if !enabled() || ffx::device_removed() {
        return false;
    }
    let Some(host) = crate::host::host() else { return false };
    static LOG_CAM: AtomicBool = AtomicBool::new(false);
    static LOG_GBUF: AtomicBool = AtomicBool::new(false);
    static LOG_TEX: AtomicBool = AtomicBool::new(false);
    dump_pass_slots_once(lookup, signal);
    let Some((size, full, camera)) = read_camera(lookup, signal) else {
        if !LOG_CAM.swap(true, Ordering::Relaxed) {
            tracing::warn!(?signal, "AMD Ray Regeneration: read_camera returned None");
        }
        return false;
    };
    let Some([base, normal_gloss, specular, motion]) = crate::gbuffer::latest_for_amd_rr(full) else {
        if !LOG_GBUF.swap(true, Ordering::Relaxed) {
            tracing::warn!(?signal, ?full, "AMD Ray Regeneration: gbuffer::latest_for_amd_rr returned None");
        }
        return false;
    };
    let (radiance, hit, depth_in, rays_in) = match signal {
        Signal::Reflections => {
            let rad = find_slot_tex(lookup, 8, size, DXGI_FORMAT_R11G11B10_FLOAT, true);
            let hit = find_slot_tex(lookup, 2, size, DXGI_FORMAT_R16G16_FLOAT, false);
            let dep = find_slot_tex(lookup, 7, size, DXGI_FORMAT_R32_FLOAT, false);
            let ray = find_slot_tex(lookup, 4, size, DXGI_FORMAT_R32_UINT, false);
            match (rad, hit, dep, ray) {
                (Some(rad), Some(hit), Some(dep), Some(ray)) => (rad, hit, dep, ray),
                (rad, hit, dep, ray) => {
                    if !LOG_TEX.swap(true, Ordering::Relaxed) {
                        tracing::warn!(
                            ?signal,
                            ?size,
                            rad = rad.is_some(),
                            hit = hit.is_some(),
                            dep = dep.is_some(),
                            ray = ray.is_some(),
                            "AMD Ray Regeneration: missing reflection bound textures"
                        );
                    }
                    return false;
                }
            }
        }
        Signal::Diffuse => {
            let rad = bound_texture_fmt(lookup(1, 15 * 8), full, Some(DXGI_FORMAT_R32_UINT), true);
            let dep = bound_texture_fmt(lookup(0, 86 * 8), full, None, false);
            match (rad, dep) {
                (Some(rad), Some(dep)) => (rad, base.clone(), dep, normal_gloss.clone()),
                (rad, dep) => {
                    if !LOG_TEX.swap(true, Ordering::Relaxed) {
                        tracing::warn!(
                            ?signal,
                            ?full,
                            rad = rad.is_some(),
                            dep = dep.is_some(),
                            "AMD Ray Regeneration: missing diffuse GI bound textures"
                        );
                    }
                    return false;
                }
            }
        }
        Signal::Shadows => {
            let rad = find_slot_tex(lookup, 10, size, DXGI_FORMAT_R16_UINT, true);
            let dep = find_slot_tex(lookup, 7, full, DXGI_FORMAT_R32_FLOAT, false);
            match (rad, dep) {
                (Some(rad), Some(dep)) => (rad, specular.clone(), dep, normal_gloss.clone()),
                (rad, dep) => {
                    if !LOG_TEX.swap(true, Ordering::Relaxed) {
                        tracing::warn!(
                            ?signal,
                            ?size,
                            ?full,
                            rad = rad.is_some(),
                            dep = dep.is_some(),
                            "AMD Ray Regeneration: missing shadow bound textures"
                        );
                    }
                    return false;
                }
            }
        }
    };

    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    if ensure_ready(&mut state, &host.device).is_err() {
        return false;
    }

    let slot_ctx = match signal {
        Signal::Reflections => &mut state.reflections,
        Signal::Diffuse => &mut state.diffuse,
        Signal::Shadows => &mut state.shadows,
    };
    if slot_ctx.as_ref().is_none_or(|c| c.size != size) {
        match DenoiserContext::create(&host.device, size, signal) {
            Ok(c) => *slot_ctx = Some(c),
            Err(e) => {
                tracing::warn!("AMD Ray Regeneration context error ({signal:?}): {e}");
                state.failed = true;
                return false;
            }
        }
    }

    let Some(api) = ffx::denoiser_api() else { return false };
    let State { failed, pipelines, reflections, diffuse, shadows } = &mut *state;
    let Some(pipe) = pipelines.as_mut() else { return false };
    let Some(dctx) = (match signal {
        Signal::Reflections => reflections.as_mut(),
        Signal::Diffuse => diffuse.as_mut(),
        Signal::Shadows => shadows.as_mut(),
    }) else {
        return false;
    };

    let [position, up, right, forward] = camera.basis;
    let view_mat = invert_rigid(&view_to_world(&camera.basis));
    let proj_mat = view_to_clip(
        2.0 * camera.scale[1].atan(),
        camera.scale[0] / camera.scale[1],
        camera.near,
        camera.far,
    );
    let last = dctx.previous.filter(|p| {
        let delta = std::array::from_fn(|i| p.basis[0][i] - position[i]);
        follows(p.number, camera.number)
            && (camera.near / p.near - 1.0).abs() < 0.01
            && (camera.far / p.far - 1.0).abs() < 0.01
            && dot(delta, delta) < 25.0
            && dot(p.basis[3], forward) > 0.94
            && dot(p.basis[1], up) > 0.94
            && (0..2).all(|i| (camera.scale[i] / p.scale[i] - 1.0).abs() < 0.05)
    });
    let prev = last.unwrap_or(camera);
    let delta = std::array::from_fn(|i| prev.basis[0][i] - position[i]);
    let z = prev.basis[3];
    let previous_z = [dot(right, z), dot(up, z), dot(forward, z), -dot(delta, z)];
    let reset = u32::from(last.is_none());

    let c0 = match signal {
        Signal::Reflections => [1.0 / proj_mat[0][0], 1.0 / proj_mat[1][1], reset as f32, 0.0],
        Signal::Diffuse | Signal::Shadows => [1.0 / proj_mat[0][0], 1.0 / proj_mat[1][1], proj_mat[2][2], proj_mat[3][2]],
    };
    let consts: [u32; 8] = [
        c0[0].to_bits(),
        c0[1].to_bits(),
        c0[2].to_bits(),
        c0[3].to_bits(),
        previous_z[0].to_bits(),
        previous_z[1].to_bits(),
        previous_z[2].to_bits(),
        previous_z[3].to_bits(),
    ];

    let base_prep = pipe.alloc_block();
    let base_comp = pipe.alloc_block();

    // Write prepare descriptors: t0..t6 + u0..u4.
    let rad_srv_fmt = match signal {
        Signal::Shadows => Some(DXGI_FORMAT_R16_UINT),
        Signal::Diffuse => Some(DXGI_FORMAT_R32_UINT),
        Signal::Reflections => None,
    };
    write_srv(&host.device, pipe.cpu_handle(base_prep + 0), &radiance, rad_srv_fmt);
    write_srv(&host.device, pipe.cpu_handle(base_prep + 1), &hit, None);
    write_srv(&host.device, pipe.cpu_handle(base_prep + 2), &depth_in, None);
    write_srv(&host.device, pipe.cpu_handle(base_prep + 3), &motion, None);
    write_srv(&host.device, pipe.cpu_handle(base_prep + 4), &normal_gloss, None);
    let albedo_src = if signal == Signal::Diffuse { &base } else { &specular };
    write_srv(&host.device, pipe.cpu_handle(base_prep + 5), albedo_src, None);
    let ray_srv_fmt = (signal == Signal::Reflections).then_some(DXGI_FORMAT_R32_UINT);
    write_srv(&host.device, pipe.cpu_handle(base_prep + 6), &rays_in, ray_srv_fmt);

    write_uav(&host.device, pipe.cpu_handle(base_prep + 7), &dctx.depth, None);
    write_uav(&host.device, pipe.cpu_handle(base_prep + 8), &dctx.motion, None);
    write_uav(&host.device, pipe.cpu_handle(base_prep + 9), &dctx.normals, None);
    write_uav(&host.device, pipe.cpu_handle(base_prep + 10), &dctx.albedo, None);
    write_uav(&host.device, pipe.cpu_handle(base_prep + 11), &dctx.noisy, None);

    // Write compose descriptors: t0=filtered, t1=noisy, t2=normals, t4=depth, t6=rays, u0=radiance/shadow.
    write_srv(&host.device, pipe.cpu_handle(base_comp + 0), &dctx.filtered, None);
    write_srv(&host.device, pipe.cpu_handle(base_comp + 1), &dctx.noisy, None);
    write_srv(&host.device, pipe.cpu_handle(base_comp + 2), &dctx.normals, None);
    write_srv(&host.device, pipe.cpu_handle(base_comp + 3), &dctx.normals, None);
    write_srv(&host.device, pipe.cpu_handle(base_comp + 4), &dctx.depth, None);
    write_srv(&host.device, pipe.cpu_handle(base_comp + 5), &dctx.normals, None);
    write_srv(&host.device, pipe.cpu_handle(base_comp + 6), &rays_in, ray_srv_fmt);

    let out_uav_fmt = match signal {
        Signal::Shadows => Some(DXGI_FORMAT_R16_UINT),
        Signal::Diffuse => Some(DXGI_FORMAT_R32_UINT),
        Signal::Reflections => None,
    };
    write_uav(&host.device, pipe.cpu_handle(base_comp + 7), &radiance, out_uav_fmt);

    let denoise_size = match signal {
        Signal::Diffuse => [(size[0] + 1) / 2, (size[1] + 1) / 2],
        _ => size,
    };
    let gx_prep = (denoise_size[0] + 7) / 8;
    let gy_prep = (denoise_size[1] + 7) / 8;
    let comp_size = if signal == Signal::Diffuse { full } else { size };
    let gx_comp = (comp_size[0] + 7) / 8;
    let gy_comp = (comp_size[1] + 7) / 8;

    // Flush pending title enhanced barriers before touching title textures.
    crate::barriers::flush(list);

    unsafe {
        // For Shadows (runs after title UAV write), transition shadow UAV -> SRV for prepare.
        // For Reflections/Diffuse (runs before title SRV read), radiance is already in SRV state.
        if signal == Signal::Shadows {
            enhanced_tex_barrier(
                &list.list7,
                &radiance,
                D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
                D3D12_BARRIER_ACCESS_SHADER_RESOURCE,
                D3D12_BARRIER_LAYOUT_UNORDERED_ACCESS,
                D3D12_BARRIER_LAYOUT_SHADER_RESOURCE,
            );
        }

        // 1. Prepare pass
        list.list.SetDescriptorHeaps(&[Some(pipe.heap.clone())]);
        list.list.SetComputeRootSignature(&pipe.root_sig);
        list.list.SetPipelineState(match signal {
            Signal::Reflections => &pipe.prepare_refl,
            Signal::Diffuse => &pipe.prepare_diff,
            Signal::Shadows => &pipe.prepare_shad,
        });
        list.list.SetComputeRoot32BitConstants(0, 8, consts.as_ptr().cast(), 0);
        list.list.SetComputeRootDescriptorTable(1, pipe.gpu_handle(base_prep));
        list.list.SetComputeRootDescriptorTable(2, pipe.gpu_handle(base_prep + 7));
        list.list.Dispatch(gx_prep, gy_prep, 1);

        // Transition internal buffers UAV -> COMPUTE_READ for FFX Denoiser
        let mut to_read = vec![
            transition(&dctx.depth, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
            transition(&dctx.motion, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
            transition(&dctx.normals, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
            transition(&dctx.noisy, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
        ];
        if signal != Signal::Shadows {
            to_read.push(transition(&dctx.albedo, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE));
        }
        list.list.ResourceBarrier(&to_read);

        // 2. FidelityFX Denoiser Dispatch
        let sig_desc = DenoiserSignal {
            input: ffx::resource(&dctx.noisy, ffx::STATE_COMPUTE_READ),
            output: ffx::resource(&dctx.filtered, ffx::STATE_UNORDERED_ACCESS),
            checkerboard_origin: 0,
        };
        let mut refl_desc = DispatchDescDenoiserIndirectSpecular {
            header: Header::new(ffx::DISPATCH_DENOISER_INDIRECT_SPECULAR),
            signal: sig_desc,
        };
        let mut diff_desc = DispatchDescDenoiserIndirectDiffuse {
            header: Header::new(ffx::DISPATCH_DENOISER_INDIRECT_DIFFUSE),
            signal: sig_desc,
        };
        let mut shad_desc = DispatchDescDenoiserAmbientOcclusion {
            header: Header::new(ffx::DISPATCH_DENOISER_AMBIENT_OCCLUSION),
            signal: sig_desc,
        };
        let next_hdr = match signal {
            Signal::Reflections => &mut refl_desc.header as *mut Header,
            Signal::Diffuse => &mut diff_desc.header as *mut Header,
            Signal::Shadows => &mut shad_desc.header as *mut Header,
        };
        let frame_idx = dctx.frame_index;
        dctx.frame_index = dctx.frame_index.wrapping_add(1);
        let mut flags = ffx::DENOISER_DISPATCH_NON_ENCODED_ALBEDO;
        if reset != 0 || frame_idx == 0 {
            flags |= ffx::DENOISER_DISPATCH_RESET;
        }
        let jitter_scale = if signal == Signal::Diffuse { 0.5 } else { 1.0 };
        let dispatch_desc = DispatchDescDenoiser {
            header: Header { kind: ffx::DISPATCH_DENOISER, next: next_hdr },
            command_list: list.list.as_raw(),
            linear_depth: ffx::resource(&dctx.depth, ffx::STATE_COMPUTE_READ),
            motion_vectors: ffx::resource(&dctx.motion, ffx::STATE_COMPUTE_READ),
            normals: ffx::resource(&dctx.normals, ffx::STATE_COMPUTE_READ),
            specular_albedo: if signal == Signal::Reflections {
                ffx::resource(&dctx.albedo, ffx::STATE_COMPUTE_READ)
            } else {
                ffx::Resource::NONE
            },
            diffuse_albedo: if signal == Signal::Diffuse {
                ffx::resource(&dctx.albedo, ffx::STATE_COMPUTE_READ)
            } else {
                ffx::Resource::NONE
            },
            motion_vector_scale: FloatCoords3D { x: 1.0, y: 1.0, z: 1.0 },
            jitter_offsets: FloatCoords2D {
                x: camera.jitter[0] * jitter_scale,
                y: camera.jitter[1] * jitter_scale,
            },
            camera_position_delta: FloatCoords3D { x: delta[0], y: delta[1], z: delta[2] },
            view: view_mat,
            projection: proj_mat,
            linear_depth_bounds: FloatBounds { min: 0.01, max: 5000.0 },
            render_size: Dimensions2D { width: denoise_size[0], height: denoise_size[1] },
            frame_index: frame_idx,
            flags,
        };
        let rc = (api.dispatch)(&mut dctx.ctx, &dispatch_desc.header);
        if rc != ffx::OK {
            tracing::warn!(rc, ?signal, "AMD Ray Regeneration: ffxDispatch failed; disabling");
            *failed = true;
            // Restore internal buffers back to UAV before bailing.
            let mut back = vec![
                transition(&dctx.depth, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
                transition(&dctx.motion, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
                transition(&dctx.normals, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
                transition(&dctx.noisy, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
            ];
            if signal != Signal::Shadows {
                back.push(transition(&dctx.albedo, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS));
            }
            list.list.ResourceBarrier(&back);
            if signal == Signal::Shadows {
                enhanced_tex_barrier(
                    &list.list7,
                    &radiance,
                    D3D12_BARRIER_ACCESS_SHADER_RESOURCE,
                    D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
                    D3D12_BARRIER_LAYOUT_SHADER_RESOURCE,
                    D3D12_BARRIER_LAYOUT_UNORDERED_ACCESS,
                );
            }
            return false;
        }

        // 3. Compose pass (filtered -> SRV, radiance/shadow -> UAV in-place)
        list.list.ResourceBarrier(&[
            transition(
                &dctx.filtered,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            ),
        ]);
        enhanced_tex_barrier(
            &list.list7,
            &radiance,
            D3D12_BARRIER_ACCESS_SHADER_RESOURCE,
            D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
            D3D12_BARRIER_LAYOUT_SHADER_RESOURCE,
            D3D12_BARRIER_LAYOUT_UNORDERED_ACCESS,
        );
        list.list.SetDescriptorHeaps(&[Some(pipe.heap.clone())]);
        list.list.SetComputeRootSignature(&pipe.root_sig);
        list.list.SetPipelineState(match signal {
            Signal::Reflections => &pipe.compose_refl,
            Signal::Diffuse => &pipe.compose_diff,
            Signal::Shadows => &pipe.compose_shad,
        });
        list.list.SetComputeRootDescriptorTable(1, pipe.gpu_handle(base_comp));
        list.list.SetComputeRootDescriptorTable(2, pipe.gpu_handle(base_comp + 7));
        list.list.Dispatch(gx_comp, gy_comp, 1);

        // Restore internal buffers to UAV for next frame
        let mut restore = vec![
            transition(&dctx.depth, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
            transition(&dctx.motion, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
            transition(&dctx.normals, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
            transition(&dctx.noisy, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
            transition(&dctx.filtered, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
        ];
        if signal != Signal::Shadows {
            restore.push(transition(&dctx.albedo, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS));
        }
        list.list.ResourceBarrier(&restore);
        if signal != Signal::Shadows {
            // Restore radiance UAV -> SRV so the title shader reads the denoised buffer.
            enhanced_tex_barrier(
                &list.list7,
                &radiance,
                D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
                D3D12_BARRIER_ACCESS_SHADER_RESOURCE,
                D3D12_BARRIER_LAYOUT_UNORDERED_ACCESS,
                D3D12_BARRIER_LAYOUT_SHADER_RESOURCE,
            );
        } else {
            enhanced_tex_barrier(
                &list.list7,
                &radiance,
                D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
                D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
                D3D12_BARRIER_LAYOUT_UNORDERED_ACCESS,
                D3D12_BARRIER_LAYOUT_UNORDERED_ACCESS,
            );
        }
    }

    if dctx.previous.is_none() || dctx.frame_index == 15 {
        tracing::info!(?size, ?signal, frame_idx = dctx.frame_index, reset, ?position, ?delta, "AMD Ray Regeneration active");
    }
    dctx.previous = Some(camera);
    list.mark_work();
    true
}

pub(crate) fn record_reflections(list: &HostList, lookup: crate::rrraw::Lookup<'_>) -> bool {
    dispatch_signal(list, lookup, Signal::Reflections)
}

pub(crate) fn record_diffuse(list: &HostList, lookup: crate::rrraw::Lookup<'_>) -> bool {
    dispatch_signal(list, lookup, Signal::Diffuse)
}

pub(crate) fn record_shadows(list: &HostList, lookup: crate::rrraw::Lookup<'_>) -> bool {
    dispatch_signal(list, lookup, Signal::Shadows)
}
