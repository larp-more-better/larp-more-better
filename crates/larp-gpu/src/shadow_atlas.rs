//! Keeps the title's local ray-traced shadow atlas readable by its lighting shaders.
//!
//! Ported from PegasusVI v2.8.0 (`crates/pegasus-gpu/src/shadow_atlas.rs`,
//! github.com/HellzYeahh/PegasusVI), Copyright (C) 2026 PegasusVI Contributors, GPL-3.0-or-later.
//!
//! The title's local-light shadow tracers and Poisson denoiser keep an `R8_UINT` atlas packed as
//! `(min(samples, 3) << 6) | round(63 * sqrt(shadow))`, but its lighting shaders read it as `v / 255`,
//! so a fully shadowed texel with 3 samples lights at 75 % (8x8/16x16 blocks). After the denoise the
//! packed atlas is saved and rewritten as linear `0..255`; before the next trace it is restored.

use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Mutex, OnceLock, Weak};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::s;

use crate::barriers::{ACCESS_COPY_DEST, ACCESS_COPY_SOURCE, ACCESS_UNORDERED_ACCESS, LAYOUT_COMMON, WHOLE};
use crate::descriptor::View;
use crate::host::HostList;
use crate::object::This;
use crate::resource::HostTexture;
use crate::rrraw::guides::surfaces;

/// What a dispatched shader does with the atlas.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Role {
    /// `CS_DenoiseShadowMaskPoissonDisc`: writes this frame's packed atlas through a UAV.
    Denoise,
    /// A `CS_TraceShadowRays_*` variant: reads last frame's packed atlas through an SRV.
    Tracer,
    /// `CS_GenerateShadowMasks_VariantC` and its pair: write the lighting atlas directly, with no
    /// denoise after them.
    Writer,
}

impl Role {
    fn of(shader_hash: &str) -> Option<Role> {
        match shader_hash {
            "b1eb5db361c10621" | "c07823591d4c66c0" => Some(Role::Denoise),
            "96ccb14ef981fd85" // Eighth
            | "0e64f14fae060d04" // Quarter
            | "002e93a6cc2aa355" // Half
            | "dbdbf36298727135" // FullAdaptive
            | "07c93bfb77fecebb" // Full
            => Some(Role::Tracer),
            "eb9a057a81d18c42" | "e6ac855a4cddb16d" => Some(Role::Writer),
            _ => None,
        }
    }

    /// Dword offset of the atlas view in the shader's compute descriptor table 1.
    fn atlas_dword(self) -> u64 {
        match self {
            Role::Denoise => 72,
            Role::Tracer => 56,
            Role::Writer => 88,
        }
    }
}

/// Reads the packed backup (`t0`) and writes linear `0..255` into the atlas (`u0`). Zero texels
/// are left alone: they are already zero in both meanings.
const UNPACK_HLSL: &str = r#"
cbuffer Size : register(b0)
{
    uint width;
    uint height;
};
Texture2D<uint> src : register(t0);
RWTexture2D<uint> dst : register(u0);

[numthreads(16, 16, 1)]
void main(uint3 id : SV_DispatchThreadID)
{
    if (id.x >= width || id.y >= height) return;
    uint b = src.Load(int3(id.xy, 0));
    if (b == 0u) return;
    float s = float(b & 63u) * (1.0f / 63.0f);
    dst[id.xy] = (uint)(s * s * 255.0f + 0.5f);
}
"#;

/// Thread-group edge of the unpack shader (`numthreads(16, 16, 1)`).
const GROUP_EDGE: u32 = 16;
/// Root constants of the unpack shader: width and height.
const SIZE_DWORDS: u32 = 2;
/// Descriptor pairs (backup SRV, atlas UAV) in the shader-visible ring.
const RING_PAIRS: u32 = 32;

/// Set once, with the reason, when something fails; nothing more is done for the run.
static DISABLED: OnceLock<String> = OnceLock::new();
static UNPACKED: AtomicBool = AtomicBool::new(false);
static RESTORED: AtomicBool = AtomicBool::new(false);

fn disable(reason: String) {
    tracing::warn!("shadow atlas: unpacking to linear is off for this run: {reason}");
    let _ = DISABLED.set(reason);
}

/// The host texture behind the atlas view `role`'s shader is bound to, with its description.
/// None unless it is a single-sample, single-slice, one-mip 2D `R8_UINT` texture.
fn bound_atlas(state: &crate::draw::State, which: Role) -> Option<(Arc<HostTexture>, D3D12_RESOURCE_DESC)> {
    let table = state.compute_table(1)?;
    let view = crate::descriptor::view(table + which.atlas_dword() * 4)?;
    let view = crate::descriptor::host::placed_texture(&view).unwrap_or(view);
    let title_resource = match (which, view) {
        (Role::Denoise | Role::Writer, View::Unordered(r, _, _)) | (Role::Tracer, View::Shader(r, _)) => r,
        _ => return None,
    };
    let texture = crate::resource::host_copy_made(title_resource as This)?;
    // SAFETY: the host texture is held alive by the Arc.
    let desc = unsafe { texture.texture.GetDesc() };
    let packed_r8 = desc.DepthOrArraySize == 1
        && desc.SampleDesc.Count == 1
        && desc.MipLevels == 1
        && desc.Format == DXGI_FORMAT_R8_UINT
        && desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D;
    static SAID: AtomicBool = AtomicBool::new(false);
    if !packed_r8 && !SAID.swap(true, Relaxed) {
        tracing::warn!(
            role = ?which,
            format = desc.Format.0,
            width = desc.Width,
            height = desc.Height,
            mips = desc.MipLevels,
            "shadow atlas: the bound atlas is not a one-mip 2D R8_UINT texture; left as the title wrote it"
        );
    }
    packed_r8.then_some((texture, desc))
}

/// Width and height of an R8_UINT atlas; a backup only fits an atlas of its own size.
fn size(d: &D3D12_RESOURCE_DESC) -> (u64, u32) {
    (d.Width, d.Height)
}

/// The packed copy of one atlas.
struct Backup {
    atlas: Weak<HostTexture>,
    size: (u64, u32),
    packed: ID3D12Resource,
    /// The atlas holds linear values and this backup is waiting to be copied back.
    restore_owed: bool,
}

impl Backup {
    fn is_for(&self, atlas: &Arc<HostTexture>) -> bool {
        self.atlas.upgrade().is_some_and(|a| Arc::ptr_eq(&a, atlas))
    }
}

/// Everything the unpack pass needs, made on first use.
struct Unpacker {
    heap: ID3D12DescriptorHeap,
    cpu_start: usize,
    gpu_start: u64,
    increment: u32,
    ring: std::sync::atomic::AtomicU32,
    root: ID3D12RootSignature,
    pipeline: ID3D12PipelineState,
    backups: Mutex<Vec<Backup>>,
}

// SAFETY: D3D12 objects may be used from any thread; the backup list is behind a mutex.
unsafe impl Send for Unpacker {}
// SAFETY: as above.
unsafe impl Sync for Unpacker {}

static UNPACKER: OnceLock<Option<Unpacker>> = OnceLock::new();

fn unpacker(device: &ID3D12Device) -> Option<&'static Unpacker> {
    UNPACKER.get_or_init(|| match Unpacker::create(device) {
        Ok(u) => Some(u),
        Err(e) => {
            disable(format!("could not create the unpack pass ({e})"));
            None
        }
    })
    .as_ref()
}

impl Unpacker {
    fn create(device: &ID3D12Device) -> windows::core::Result<Unpacker> {
        let range = |kind, at| D3D12_DESCRIPTOR_RANGE {
            RangeType: kind,
            NumDescriptors: 1,
            BaseShaderRegister: 0,
            RegisterSpace: 0,
            OffsetInDescriptorsFromTableStart: at,
        };
        // t0, then u0, next to each other in the ring.
        let ranges = [range(D3D12_DESCRIPTOR_RANGE_TYPE_SRV, 0), range(D3D12_DESCRIPTOR_RANGE_TYPE_UAV, 1)];
        let params = [
            crate::host::root_param_constants(0, SIZE_DWORDS),
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                        NumDescriptorRanges: ranges.len() as u32,
                        pDescriptorRanges: ranges.as_ptr(),
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
        ];
        let root = crate::host::root_signature_from_params(device, &params)?;
        let code = crate::host::compile(UNPACK_HLSL, s!("main"), s!("cs_5_1"))?;
        let kind = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
        // SAFETY: the bytecode outlives the call; plain creation calls and queries.
        unsafe {
            let pipeline: ID3D12PipelineState = device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                ..Default::default()
            })?;
            let heap: ID3D12DescriptorHeap = device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: kind,
                NumDescriptors: RING_PAIRS * 2,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                NodeMask: 0,
            })?;
            Ok(Unpacker {
                cpu_start: heap.GetCPUDescriptorHandleForHeapStart().ptr,
                gpu_start: heap.GetGPUDescriptorHandleForHeapStart().ptr,
                increment: device.GetDescriptorHandleIncrementSize(kind),
                heap,
                ring: std::sync::atomic::AtomicU32::new(0),
                root,
                pipeline,
                backups: Mutex::new(Vec::new()),
            })
        }
    }

    /// The backup to copy `atlas` into before unpacking it, marked as owed a restore. Made on
    /// first use, or again when the atlas changed shape.
    fn backup_for_unpack(
        &self,
        device: &ID3D12Device,
        atlas: &Arc<HostTexture>,
        desc: &D3D12_RESOURCE_DESC,
    ) -> Option<ID3D12Resource> {
        let wanted = size(desc);
        let mut backups = self.backups.lock().unwrap_or_else(|e| e.into_inner());
        backups.retain(|b| b.atlas.strong_count() > 0);
        if let Some(at) = backups.iter().position(|b| b.is_for(atlas)) {
            if backups[at].size == wanted {
                let b = &mut backups[at];
                b.restore_owed = true;
                return Some(b.packed.clone());
            }
            backups.swap_remove(at);
        }
        let texture = make_backup(device, desc)?;
        tracing::info!(
            width = desc.Width,
            height = desc.Height,
            backups = backups.len() + 1,
            "shadow atlas: made a backup of the packed atlas"
        );
        backups.push(Backup {
            atlas: Arc::downgrade(atlas),
            size: wanted,
            packed: texture.clone(),
            restore_owed: true,
        });
        Some(texture)
    }

    /// The backup to copy back into `atlas` before a tracer reads it, if one is owed and still
    /// fits. Clears the debt, so later tracers in the same frame read the restored atlas as is.
    fn backup_for_restore(&self, atlas: &Arc<HostTexture>, desc: &D3D12_RESOURCE_DESC) -> Option<ID3D12Resource> {
        let mut backups = self.backups.lock().unwrap_or_else(|e| e.into_inner());
        let b = backups.iter_mut().find(|b| b.is_for(atlas))?;
        if !b.restore_owed || b.size != size(desc) {
            return None;
        }
        b.restore_owed = false;
        Some(b.packed.clone())
    }

    /// Whether `atlas` has a backup.
    fn backs_up(&self, atlas: &Arc<HostTexture>) -> bool {
        self.backups.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|b| b.is_for(atlas))
    }

    /// Whether any atlas holds linear values and waits for its packed copy.
    fn restore_owed(&self) -> bool {
        self.backups.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|b| b.restore_owed)
    }

    fn cpu(&self, index: u32) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        D3D12_CPU_DESCRIPTOR_HANDLE { ptr: self.cpu_start + (index * self.increment) as usize }
    }

    fn gpu(&self, index: u32) -> D3D12_GPU_DESCRIPTOR_HANDLE {
        D3D12_GPU_DESCRIPTOR_HANDLE { ptr: self.gpu_start + u64::from(index * self.increment) }
    }
}

/// A default-heap texture like the atlas, in the common layout, for its packed copy.
fn make_backup(device: &ID3D12Device, atlas: &D3D12_RESOURCE_DESC) -> Option<ID3D12Resource> {
    let desc = D3D12_RESOURCE_DESC {
        Alignment: 0,
        MipLevels: 1,
        Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
        Flags: D3D12_RESOURCE_FLAGS::default(),
        ..*atlas
    };
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let mut texture: Option<ID3D12Resource> = None;
    // SAFETY: a plain committed 2D texture; the out pointer is ours.
    let made = unsafe {
        device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut texture)
    };
    match (made, texture) {
        (Ok(()), Some(texture)) => {
            crate::hostmem::committed(crate::hostmem::Pool::Textures, &heap, &texture);
            crate::residency::set_resource(device, &texture, crate::residency::Priority::Critical);
            Some(texture)
        }
        (failure, _) => {
            disable(format!(
                "could not make a {}x{} backup of format {} ({failure:?})",
                atlas.Width, atlas.Height, atlas.Format.0
            ));
            None
        }
    }
}

/// Subresource 0 of `texture` as a copy location. The pointer is borrowed, not added to.
fn subresource_0(texture: &ID3D12Resource) -> D3D12_TEXTURE_COPY_LOCATION {
    D3D12_TEXTURE_COPY_LOCATION {
        // SAFETY: the location does not release the interface; `texture` outlives its use.
        pResource: unsafe { std::mem::transmute_copy(texture) },
        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
    }
}

/// Records a whole-texture copy from `src` to `dst`, moving each from its layout (`*_rests`) to
/// the copy's access and back, then keeps both alive on the list.
fn copy_texture(list: &HostList, dst: &ID3D12Resource, dst_rests: u32, src: &ID3D12Resource, src_rests: u32) {
    let [dst_in, dst_out] = crate::barriers::around(dst, WHOLE, dst_rests, ACCESS_COPY_DEST);
    let [src_in, src_out] = crate::barriers::around(src, WHOLE, src_rests, ACCESS_COPY_SOURCE);
    // The title's barriers wait on the list until a command needs them.
    crate::barriers::flush(list);
    list.mark_work();
    let l = &list.list;
    // SAFETY: an open list and live textures, both kept on the list below.
    unsafe {
        crate::barriers::record_textures(l, &[dst_in, src_in]);
        l.CopyTextureRegion(&subresource_0(dst), 0, 0, 0, &subresource_0(src), None);
        crate::barriers::record_textures(l, &[dst_out, src_out]);
    }
    list.keep(dst);
    list.keep(src);
}

/// The atlas a dispatch of `role` is bound to, with its description and its layout at this
/// point of the list.
struct Bound {
    atlas: Arc<HostTexture>,
    desc: D3D12_RESOURCE_DESC,
    layout: u32,
}

/// None (nothing to record) when the atlas is missing, not packed R8, or its layout is unknown.
fn bound(list: &HostList, state: &crate::draw::State, role: Role) -> Option<Bound> {
    let (atlas, desc) = bound_atlas(state, role)?;
    let Some(layout) = list.layout_now(&atlas) else {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::warn!(role = ?role, "shadow atlas: the atlas's layout in the list is not known; left as is (said once)");
        }
        return None;
    };
    Some(Bound { atlas, desc, layout })
}

/// What the first frames with atlas work did, counted for the evidence lines in the log.
#[derive(Clone, Copy)]
enum Count {
    DenoiseDirect,
    DenoiseIndirect,
    TracerDirect,
    TracerIndirect,
    Unpack,
    RestoreBeforeTrace,
    RestoreBeforeDenoise,
    Writer,
    WriterAfterUnpack,
    RestoreBeforeWriter,
}

const COUNTS: usize = 10;
/// Frames per evidence line, and lines written in the run.
const WINDOW: u64 = 60;
const WINDOWS: u64 = 10;
static COUNTED: [std::sync::atomic::AtomicU64; COUNTS] = [const { std::sync::atomic::AtomicU64::new(0) }; COUNTS];
static WINDOW_START: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(u64::MAX);
static WINDOWS_SAID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn count(what: Count) {
    if WINDOWS_SAID.load(Relaxed) >= WINDOWS {
        return;
    }
    let frame = crate::frame::current();
    let start = WINDOW_START.load(Relaxed);
    if start == u64::MAX {
        let _ = WINDOW_START.compare_exchange(u64::MAX, frame, Relaxed, Relaxed);
    } else if frame >= start + WINDOW && WINDOW_START.compare_exchange(start, frame, Relaxed, Relaxed).is_ok() {
        let n: [u64; COUNTS] = std::array::from_fn(|i| COUNTED[i].swap(0, Relaxed));
        WINDOWS_SAID.fetch_add(1, Relaxed);
        tracing::info!(
            frames = frame - start,
            denoise_direct = n[0],
            denoise_indirect = n[1],
            tracer_direct = n[2],
            tracer_indirect = n[3],
            unpacks = n[4],
            restores_before_trace = n[5],
            restores_before_denoise = n[6],
            writers = n[7],
            writers_after_unpack = n[8],
            restores_before_writer = n[9],
            "shadow atlas: passes in the last frames"
        );
    }
    COUNTED[what as usize].fetch_add(1, Relaxed);
}

/// Whether the direct writers get a restore before and an unpack after, as the denoiser does;
/// off with `LARP_ATLAS_EXTRA_WRITERS=0` (their counts are logged either way).
fn writers_handled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("LARP_ATLAS_EXTRA_WRITERS").map_or(true, |v| v.trim() != "0");
        tracing::info!(on, "shadow atlas: direct writers restored before and unpacked after (LARP_ATLAS_EXTRA_WRITERS)");
        on
    })
}

/// Frame of the last unpack, to tell a direct writer that comes after it.
static LAST_UNPACK: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(u64::MAX);

/// Once per run: whether a direct writer's atlas (table 1 dword 88) is a texture the denoiser's
/// atlas was backed up from, and what its dword 80 holds.
fn say_writer_atlas(list: &HostList, state: &crate::draw::State, shader_hash: &str) {
    static SAID: AtomicBool = AtomicBool::new(false);
    if SAID.swap(true, Relaxed) {
        return;
    }
    let atlas = bound_atlas(state, Role::Writer);
    let known = atlas.as_ref().is_some_and(|(a, _)| {
        UNPACKER.get().and_then(Option::as_ref).is_some_and(|u| u.backs_up(a))
    });
    let dword_80 = state
        .compute_table(1)
        .and_then(|t| crate::descriptor::view(t + 80 * 4))
        .map(|v| match v {
            View::Unordered(..) => "unordered view",
            View::Shader(..) => "shader view",
            _ => "other view",
        });
    tracing::info!(
        shader = shader_hash,
        dword_88_r8_atlas = atlas.is_some(),
        dword_88_is_denoised_atlas = known,
        layout = atlas.as_ref().and_then(|(a, _)| list.layout_now(a)),
        dword_80 = dword_80.unwrap_or("none"),
        "shadow atlas: a direct writer's atlas"
    );
}

/// Called just before a dispatch is recorded (`direct`: by `Dispatch`, else `ExecuteIndirect`).
/// An atlas a tracer reads, or a denoiser writes, that was unpacked for lighting gets its packed
/// copy back first, so tracers read exact history and every unpack starts from packed bytes.
pub(crate) fn restore_before(list: &HostList, state: &crate::draw::State, shader_hash: &str, direct: bool) {
    let Some(role) = Role::of(shader_hash) else { return };
    count(match (role, direct) {
        (Role::Denoise, true) => Count::DenoiseDirect,
        (Role::Denoise, false) => Count::DenoiseIndirect,
        (Role::Tracer, true) => Count::TracerDirect,
        (Role::Tracer, false) => Count::TracerIndirect,
        (Role::Writer, _) => Count::Writer,
    });
    if role == Role::Writer {
        if LAST_UNPACK.load(Relaxed) == crate::frame::current() {
            count(Count::WriterAfterUnpack);
        }
        say_writer_atlas(list, state, shader_hash);
        if !writers_handled() {
            return;
        }
    }
    let Some(unpacker) = UNPACKER.get().and_then(Option::as_ref) else { return };
    if DISABLED.get().is_some() || !unpacker.restore_owed() {
        return;
    }
    let Some(Bound { atlas, desc, layout }) = bound(list, state, role) else { return };
    let Some(backup) = unpacker.backup_for_restore(&atlas, &desc) else { return };
    crate::cardzones::own(list, "layer: local shadow atlas, packed values restored");
    copy_texture(list, &atlas.texture, layout, &backup, LAYOUT_COMMON);
    count(match role {
        Role::Tracer => Count::RestoreBeforeTrace,
        Role::Denoise => Count::RestoreBeforeDenoise,
        Role::Writer => Count::RestoreBeforeWriter,
    });
    if !RESTORED.swap(true, Relaxed) {
        tracing::info!(
            shader = shader_hash,
            width = desc.Width,
            height = desc.Height,
            "shadow atlas: packed values restored before a local shadow pass"
        );
    }
}

/// Called just after a dispatch is recorded. For the denoiser and the direct writers, saves the packed atlas it just
/// wrote and rewrites the atlas as linear `0..255` for the lighting shaders.
pub(crate) fn unpack_after(list: &HostList, state: &mut crate::draw::State, shader_hash: &str) {
    let Some(role @ (Role::Denoise | Role::Writer)) = Role::of(shader_hash) else { return };
    if DISABLED.get().is_some() || (role == Role::Writer && !writers_handled()) {
        return;
    }
    let Some(Bound { atlas, desc, layout }) = bound(list, state, role) else { return };
    let Some(host) = crate::host::host() else { return };
    let Some(unpacker) = unpacker(&host.device) else { return };
    let Some(backup) = unpacker.backup_for_unpack(&host.device, &atlas, &desc) else { return };
    crate::cardzones::own(list, "layer: local shadow atlas unpacked to linear");
    // Save the packed bytes first; the unpack then reads them from the backup.
    copy_texture(list, &backup, LAYOUT_COMMON, &atlas.texture, layout);
    let first = unpacker.ring.fetch_add(1, Relaxed) % RING_PAIRS * 2;
    let read = D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: DXGI_FORMAT_R8_UINT,
        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_SRV { MipLevels: 1, ..Default::default() } },
    };
    let write = D3D12_UNORDERED_ACCESS_VIEW_DESC {
        Format: DXGI_FORMAT_R8_UINT,
        ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
        Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_UAV::default() },
    };
    let extent = [desc.Width as u32, desc.Height];
    let to_uav = (!crate::barriers::holds(layout, ACCESS_UNORDERED_ACCESS))
        .then(|| surfaces::bracket(&atlas.texture, surfaces::Use::Write, layout));
    let l = &list.list;
    // SAFETY: an open list; slots of our ring; the atlas and the backup are kept on the list by
    // `copy_texture`; our heap, root signature and pipeline live for the process.
    unsafe {
        host.device.CreateShaderResourceView(&backup, Some(&read), unpacker.cpu(first));
        crate::shows::wrote(unpacker.cpu(first), Some(&backup), "as the shadow atlas's packed backup (SRV)");
        host.device.CreateUnorderedAccessView(&atlas.texture, None::<&ID3D12Resource>, Some(&write), unpacker.cpu(first + 1));
        crate::shows::wrote(unpacker.cpu(first + 1), Some(&atlas.texture), "as the shadow atlas's linear unpack (UAV)");
        if let Some([there, _]) = &to_uav {
            crate::barriers::record_textures(l, std::slice::from_ref(there));
        }
        l.SetDescriptorHeaps(&[Some(unpacker.heap.clone())]);
        l.SetComputeRootSignature(&unpacker.root);
        l.SetPipelineState(&unpacker.pipeline);
        l.SetComputeRoot32BitConstants(0, SIZE_DWORDS, extent.as_ptr().cast(), 0);
        l.SetComputeRootDescriptorTable(1, unpacker.gpu(first));
        l.Dispatch(extent[0].div_ceil(GROUP_EDGE), extent[1].div_ceil(GROUP_EDGE), 1);
        if let Some([_, back]) = &to_uav {
            crate::barriers::record_textures(l, std::slice::from_ref(back));
        }
    }
    // Our heap, root signature and pipeline replaced the title's bindings.
    state.after_foreign(list);
    count(Count::Unpack);
    LAST_UNPACK.store(crate::frame::current(), Relaxed);
    if !UNPACKED.swap(true, Relaxed) {
        tracing::info!(
            size = format_args!("{}x{}", desc.Width, desc.Height),
            layout,
            "shadow atlas: unpacked to linear 0..255 after the Poisson denoise"
        );
    }
}

/// The unpack shader's arithmetic on the CPU, for tests.
#[cfg(test)]
fn unpack_2_6_to_linear_u8(packed: u8) -> u8 {
    if packed == 0 {
        return 0;
    }
    let s = f32::from(packed & 63) * (1.0f32 / 63.0f32);
    (s * s * 255.0f32 + 0.5f32) as u8
}

/// CPU mirror of the fixed denoiser's `2:6` atlas pack (`(min(k, 3) << 6) | min(63, round(63 * sqrt(sat(v))))`).
#[cfg(test)]
fn pack_2_6_shadow(sample_count: u8, value: f32) -> u8 {
    let clamped = if value.is_finite() { value.clamp(0.0, 1.0) } else { 0.0 };
    let payload = ((63.0f32 * clamped.sqrt() + 0.5f32) as u32).min(63) as u8;
    ((sample_count.min(3)) << 6) | payload
}

#[cfg(test)]
mod tests {
    use super::{Role, pack_2_6_shadow, unpack_2_6_to_linear_u8};

    #[test]
    fn unpack_2_6_handles_sample_count_bits_and_endpoints() {
        for k in 0u8..=3 {
            assert_eq!(unpack_2_6_to_linear_u8(k << 6), 0);
        }
        for k in 0u8..=3 {
            assert_eq!(unpack_2_6_to_linear_u8((k << 6) | 63), 255);
        }
        for k in 0u8..=3 {
            let mut prev = 0u8;
            for m in 0u8..=63 {
                let v = unpack_2_6_to_linear_u8((k << 6) | m);
                assert!(v >= prev);
                prev = v;
            }
        }
        let mid = unpack_2_6_to_linear_u8((3 << 6) | 32);
        assert!((65..=67).contains(&mid), "unexpected midpoint {mid}");
    }

    #[test]
    fn poisson_wide_penumbra_unnormalized_sum_wraps_twice_and_normalized_fix_is_monotonic() {
        let mut buggy_wrap_drops = 0usize;
        let mut prev_buggy = 0u8;
        let mut poisoned_k_seen = false;
        let mut prev_fixed = 0u8;
        for step in 0..=200 {
            let p = step as f32 / 200.0;
            let sum9 = 9.0 * p;
            let buggy_packed = (63.0f32 * sum9.sqrt() + 0.5f32) as u8;
            if (buggy_packed >> 6) != 0 {
                poisoned_k_seen = true;
            }
            let buggy_unpacked = unpack_2_6_to_linear_u8(buggy_packed);
            if prev_buggy > 200 && buggy_unpacked < 50 {
                buggy_wrap_drops += 1;
            }
            prev_buggy = buggy_unpacked;
            let fixed_packed = pack_2_6_shadow(0, sum9 * (1.0f32 / 9.0f32));
            assert_eq!(fixed_packed >> 6, 0, "sample_count bits must stay 0");
            let fixed_unpacked = unpack_2_6_to_linear_u8(fixed_packed);
            assert!(fixed_unpacked >= prev_fixed, "fixed unpack regressed at step {step}: {fixed_unpacked} < {prev_fixed}");
            prev_fixed = fixed_unpacked;
        }
        assert_eq!(buggy_wrap_drops, 2, "un-normalized 9-tap sum must wrap twice");
        assert!(poisoned_k_seen, "un-normalized 9-tap sum must overflow bits 6..7");
        assert_eq!(prev_fixed, 255);
        assert_eq!(pack_2_6_shadow(0, 9.0), 63);
        assert_eq!(pack_2_6_shadow(2, f32::NAN), 2 << 6);
    }

    #[test]
    fn roles_and_views() {
        assert_eq!(Role::of("b1eb5db361c10621"), Some(Role::Denoise));
        assert_eq!(Role::of("c07823591d4c66c0"), Some(Role::Denoise));
        for tracer in ["96ccb14ef981fd85", "0e64f14fae060d04", "002e93a6cc2aa355", "dbdbf36298727135", "07c93bfb77fecebb"] {
            assert_eq!(Role::of(tracer), Some(Role::Tracer));
        }
        assert_eq!(Role::of("0000000000000000"), None);
        assert_eq!(Role::Denoise.atlas_dword(), 72);
        assert_eq!(Role::Tracer.atlas_dword(), 56);
        for writer in ["eb9a057a81d18c42", "e6ac855a4cddb16d"] {
            assert_eq!(Role::of(writer), Some(Role::Writer));
        }
    }
}
