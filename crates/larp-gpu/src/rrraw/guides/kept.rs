//! The layer's own copies of what the water and glass guides read.
//!
//! The title records its lists on several threads and in any order: the evaluate is often recorded
//! before the lists that hold this frame's water and glass resolves, and the title releases some of
//! the textures those resolves read (the ray owners) before the evaluate runs. So the evaluate can
//! neither find the title's textures reliably nor name the layout they are in.
//!
//! Here each producer dispatch is followed by a compute copy of what it just read. The title has
//! those textures readable for its own dispatch, so the copy needs no barrier on them. The evaluate
//! always records the water and glass passes over the copies, and then clears the two surfaces: on
//! the GPU, in submission order, a frame without water or glass finds an empty surface.

use std::sync::OnceLock;

use windows::Win32::Graphics::Direct3D12::ID3D12Resource;
use windows::Win32::Graphics::Dxgi::Common::*;

use crate::host::HostList;

use super::super::distance::depth_view;
use super::super::energy::{
    ComputePass, Constants, OutputState, ReadView, WriteView, cached_pass, check_texture, groups,
    texture_desc, validate_slice,
};
use super::water::BIAS_AT;
use super::{Target, glass, water};

static WATER_SURFACE: Target = Target::new();
/// Depth in x, the frame's roughness bias in y.
static WATER_DEPTH: Target = Target::new();
static WATER_HIT: Target = Target::new();
static WATER_OWNERS: Target = Target::new();
static GLASS_LAYER: Target = Target::new();
static GLASS_HIT: Target = Target::new();
static GLASS_OWNERS: Target = Target::new();

const HIT: DXGI_FORMAT = DXGI_FORMAT_R16G16_FLOAT;
const OWNERS: DXGI_FORMAT = DXGI_FORMAT_R32_UINT;
const SURFACE: DXGI_FORMAT = DXGI_FORMAT_R8G8B8A8_UNORM;
pub(super) const DEPTH: DXGI_FORMAT = DXGI_FORMAT_R32G32_FLOAT;
const LAYER: DXGI_FORMAT = DXGI_FORMAT_R32G32_UINT;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Layer {
    Water,
    Glass,
}

fn grid_of(rays: &ID3D12Resource, render: [u32; 2]) -> Result<[u32; 2], &'static str> {
    [render, render.map(|n| n.div_ceil(2))]
        .into_iter()
        .find(|&grid| {
            // SAFETY: a live texture.
            let desc = unsafe { rays.GetDesc() };
            desc.Width == u64::from(grid[0]) && desc.Height == grid[1]
        })
        .ok_or("the ray distances are neither full nor half size")
}

/// After the water prepass: its surface, depth and roughness bias. The inputs are readable by
/// compute, as the dispatch just before left them.
pub(super) fn water_surface(
    list: &HostList,
    render: [u32; 2],
    surface: &ID3D12Resource,
    depth: &ID3D12Resource,
    bias: Constants<'_, f32>,
) -> Result<(), &'static str> {
    static PASS: OnceLock<Result<ComputePass, &'static str>> = OnceLock::new();
    const ROOT: &str = "RootConstants(num32BitConstants=4, b0), DescriptorTable(SRV(t0, numDescriptors=3), UAV(u0, numDescriptors=2))";
    let format = texture_desc(surface, render)?.Format;
    if !matches!(format, DXGI_FORMAT_R8G8B8A8_UNORM | DXGI_FORMAT_R8G8B8A8_TYPELESS) {
        return Err("raw reflection water surface format is invalid");
    }
    let (frame, bits, gpu) = match bias {
        Constants::Cpu(value) => (ReadView::Raw(None), value.to_bits(), 0),
        Constants::Gpu(slice) => {
            validate_slice(&slice, BIAS_AT + 4)?;
            (ReadView::Raw(Some(slice)), BIAS_AT, 1)
        }
    };
    let surface_out = WATER_SURFACE.acquire(render, SURFACE)?;
    let depth_out = WATER_DEPTH.acquire(render, DEPTH)?;
    cached_pass(&PASS, ROOT, "", WATER_SOURCE)?
        .plan(
            [ReadView::texture(surface, SURFACE), depth_view(depth, render)?, frame],
            [
                WriteView::texture(&surface_out, render, SURFACE)?,
                WriteView::texture(&depth_out, render, DEPTH)?,
            ],
            [render[0], render[1], bits, gpu],
            groups(render, 8),
            OutputState::Read,
        )?
        .record(list);
    Ok(())
}

/// After a water or glass resolve: the traced distances and who owns each ray.
pub(super) fn rays(
    list: &HostList,
    layer: Layer,
    render: [u32; 2],
    hit: &ID3D12Resource,
    owners: Option<&ID3D12Resource>,
) -> Result<(), &'static str> {
    static PASS: OnceLock<Result<ComputePass, &'static str>> = OnceLock::new();
    const ROOT: &str = "RootConstants(num32BitConstants=4, b0), DescriptorTable(SRV(t0, numDescriptors=2), UAV(u0, numDescriptors=2))";
    let grid = grid_of(hit, render)?;
    check_texture(hit, grid, HIT)?;
    let owners = owners.filter(|owners| check_texture(owners, grid, OWNERS).is_ok());
    let (hit_out, owners_out) = match layer {
        Layer::Water => (&WATER_HIT, &WATER_OWNERS),
        Layer::Glass => (&GLASS_HIT, &GLASS_OWNERS),
    };
    let hit_out = hit_out.acquire(grid, HIT)?;
    let owners_out = owners_out.acquire(grid, OWNERS)?;
    cached_pass(&PASS, ROOT, "", RAYS_SOURCE)?
        .plan(
            [ReadView::texture(hit, HIT), ReadView::optional_texture(owners, OWNERS)],
            [WriteView::texture(&hit_out, grid, HIT)?, WriteView::texture(&owners_out, grid, OWNERS)?],
            [grid[0], grid[1], u32::from(owners.is_some()), 0],
            groups(grid, 8),
            OutputState::Read,
        )?
        .record(list);
    Ok(())
}

/// After the glass resolve: the front glass layer (normal, roughness and depth).
pub(super) fn glass_layer(list: &HostList, render: [u32; 2], layer: &ID3D12Resource) -> Result<(), &'static str> {
    static PASS: OnceLock<Result<ComputePass, &'static str>> = OnceLock::new();
    const ROOT: &str = "RootConstants(num32BitConstants=4, b0), DescriptorTable(SRV(t0, numDescriptors=1), UAV(u0, numDescriptors=1))";
    let format = texture_desc(layer, render)?.Format;
    if !matches!(format, DXGI_FORMAT_R32G32_UINT | DXGI_FORMAT_R32G32_TYPELESS) {
        return Err("raw reflection glass layer format is invalid");
    }
    let out = GLASS_LAYER.acquire(render, LAYER)?;
    cached_pass(&PASS, ROOT, "", LAYER_SOURCE)?
        .plan(
            [ReadView::texture(layer, LAYER)],
            [WriteView::texture(&out, render, LAYER)?],
            [render[0], render[1], 0, 0],
            groups(render, 8),
            OutputState::Read,
        )?
        .record(list);
    Ok(())
}

/// The copies an evaluate at `render` reads; a layer is absent until it was copied once at this size.
pub(crate) struct Current {
    render: [u32; 2],
    water: Option<Water>,
    glass: Option<Glass>,
}

struct Water {
    surface: ID3D12Resource,
    depth: ID3D12Resource,
    hit: ID3D12Resource,
    owners: ID3D12Resource,
    grid: [u32; 2],
}

struct Glass {
    layer: ID3D12Resource,
    hit: ID3D12Resource,
    owners: ID3D12Resource,
    grid: [u32; 2],
}

pub(crate) fn current(render: [u32; 2]) -> Current {
    let sized = |target: &Target| target.held().filter(|(size, _)| *size == render).map(|(_, texture)| texture);
    // Of one trace: the distances and the owners are copied by one pass, at one size.
    let traced = |hit: &Target, owners: &Target| {
        let ((grid, hit), (size, owners)) = hit.held().zip(owners.held())?;
        (grid == size && (grid == render || grid == render.map(|n| n.div_ceil(2)))).then_some((hit, owners, grid))
    };
    let water = || {
        let (hit, owners, grid) = traced(&WATER_HIT, &WATER_OWNERS)?;
        Some(Water { surface: sized(&WATER_SURFACE)?, depth: sized(&WATER_DEPTH)?, hit, owners, grid })
    };
    let glass = || {
        let (hit, owners, grid) = traced(&GLASS_HIT, &GLASS_OWNERS)?;
        Some(Glass { layer: sized(&GLASS_LAYER)?, hit, owners, grid })
    };
    Current { render, water: water(), glass: glass() }
}

impl Current {
    pub(crate) fn water<'a>(&'a self, scene_depth: &'a ID3D12Resource) -> Option<water::Inputs<'a>> {
        self.water.as_ref().map(|water| water::Inputs {
            surface: &water.surface,
            surface_depth: &water.depth,
            scene_depth,
            distance: &water.hit,
            owners: Some(&water.owners),
            grid: water.grid,
            // In the copied depth's second channel.
            roughness_bias: Constants::Cpu(0.0),
        })
    }

    pub(crate) fn glass<'a>(
        &'a self,
        scene_depth: &'a ID3D12Resource,
        diffuse_albedo: &'a ID3D12Resource,
    ) -> Option<glass::Inputs<'a>> {
        self.glass.as_ref().map(|glass| glass::Inputs {
            layer: &glass.layer,
            scene_depth,
            distance: &glass.hit,
            owners: Some(&glass.owners),
            grid: glass.grid,
            diffuse_albedo,
        })
    }

    /// After the guide passes: empties the surfaces, so the next frame shows only what it draws.
    pub(crate) fn used(&self, list: &HostList) -> Result<(), &'static str> {
        static WATER: OnceLock<Result<ComputePass, &'static str>> = OnceLock::new();
        static GLASS: OnceLock<Result<ComputePass, &'static str>> = OnceLock::new();
        const ROOT: &str = "RootConstants(num32BitConstants=4, b0), DescriptorTable(UAV(u0, numDescriptors=1))";
        let words = [self.render[0], self.render[1], 0, 0];
        let groups = groups(self.render, 8);
        if let Some(water) = &self.water {
            let out = WriteView::texture(&water.surface, self.render, SURFACE)?;
            cached_pass(&WATER, ROOT, "", CLEAR_WATER)?.plan([], [out], words, groups, OutputState::Read)?.record(list);
        }
        if let Some(glass) = &self.glass {
            let out = WriteView::texture(&glass.layer, self.render, LAYER)?;
            cached_pass(&GLASS, ROOT, "", CLEAR_GLASS)?.plan([], [out], words, groups, OutputState::Read)?.record(list);
        }
        Ok(())
    }
}

pub(super) fn clear() {
    for target in [
        &WATER_SURFACE, &WATER_DEPTH, &WATER_HIT, &WATER_OWNERS, &GLASS_LAYER, &GLASS_HIT, &GLASS_OWNERS,
    ] {
        target.clear();
    }
}

const WATER_SOURCE: &str = r#"
cbuffer Set : register(b0) { uint2 size; uint bias_bits; uint gpu_bias; };
Texture2D<float4> surface_in : register(t0);
Texture2D<float> depth_in : register(t1);
ByteAddressBuffer frame_in : register(t2);
RWTexture2D<unorm float4> surface_out : register(u0);
RWTexture2D<float2> depth_out : register(u1);
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    if (any(id.xy >= size)) return;
    surface_out[id.xy] = surface_in[id.xy];
    depth_out[id.xy] = float2(depth_in[id.xy], asfloat(gpu_bias != 0u ? frame_in.Load(bias_bits) : bias_bits));
}
"#;

// Without owners every ray counts as traced for water and for glass: bit 31 alone.
const RAYS_SOURCE: &str = r#"
cbuffer Set : register(b0) { uint2 size; uint has_owners; uint unused; };
Texture2D<float2> hit_in : register(t0);
Texture2D<uint> owners_in : register(t1);
RWTexture2D<float2> hit_out : register(u0);
RWTexture2D<uint> owners_out : register(u1);
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    if (any(id.xy >= size)) return;
    hit_out[id.xy] = hit_in[id.xy];
    owners_out[id.xy] = has_owners != 0u ? owners_in[id.xy] : 0x80000000u;
}
"#;

const LAYER_SOURCE: &str = r#"
cbuffer Set : register(b0) { uint2 size; uint2 unused; };
Texture2D<uint2> layer_in : register(t0);
RWTexture2D<uint2> layer_out : register(u0);
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    if (any(id.xy >= size)) return;
    layer_out[id.xy] = layer_in[id.xy];
}
"#;

const CLEAR_WATER: &str = r#"
cbuffer Set : register(b0) { uint2 size; uint2 unused; };
RWTexture2D<unorm float4> surface_out : register(u0);
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    if (all(id.xy < size)) surface_out[id.xy] = 0.0;
}
"#;

const CLEAR_GLASS: &str = r#"
cbuffer Set : register(b0) { uint2 size; uint2 unused; };
RWTexture2D<uint2> layer_out : register(u0);
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    if (all(id.xy < size)) layer_out[id.xy] = uint2(0u, 0u);
}
"#;
