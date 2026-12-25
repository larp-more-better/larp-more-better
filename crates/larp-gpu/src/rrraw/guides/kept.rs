use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, MutexGuard, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use crate::barriers;
use crate::host::HostList;

use super::super::distance::depth_view;
use super::super::energy::{
    BufferSlice, ComputePass, Constants, OutputState, Prepared, ReadView, WriteView, cached_pass,
    groups,
};
use super::super::{ConstantSlice, hit, state, trace_grid, word};
use super::surfaces::{self, BIAS_BYTES, Kind, Lookup, Request, Slot, TitleView};
use super::{KEPT_RAYS, glass, guide_texture, water};

const SURFACE_AT: u64 = 0;
const RAYS_AT: u64 = 4;
const FRESH_FRAMES: u64 = 8;
const REPORT_SERIAL: u64 = u64::MAX;
const LAYERS: [Layer; 2] = [Layer::Water, Layer::Glass];

const WATER_ROOT: &str = "RootConstants(num32BitConstants=2, b0), DescriptorTable(SRV(t0, numDescriptors=2), UAV(u0, numDescriptors=2))";
const GLASS_ROOT: &str = "RootConstants(num32BitConstants=2, b0), DescriptorTable(SRV(t0, numDescriptors=1), UAV(u0, numDescriptors=1))";
const RAYS_ROOT: &str = "RootConstants(num32BitConstants=4, b0), DescriptorTable(SRV(t0, numDescriptors=2), UAV(u0, numDescriptors=1))";
const REPORT_ROOT: &str = "RootConstants(num32BitConstants=1, b0), DescriptorTable(SRV(t0, numDescriptors=2), UAV(u0, numDescriptors=1))";

static WATER_PASS: OnceLock<Result<ComputePass, &'static str>> = OnceLock::new();
static GLASS_PASS: OnceLock<Result<ComputePass, &'static str>> = OnceLock::new();
static RAYS_PASS: OnceLock<Result<ComputePass, &'static str>> = OnceLock::new();
static REPORT_PASS: OnceLock<Result<ComputePass, &'static str>> = OnceLock::new();

static KEPT: [Mutex<Option<Kept>>; 2] = [const { Mutex::new(None) }; 2];
static RINGS: [OnceLock<Result<hit::MismatchRing, &'static str>>; 2] =
    [const { OnceLock::new() }; 2];
static LANDED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
static STALE: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Layer {
    Water,
    Glass,
}

#[derive(Clone)]
struct Kept {
    generation: u64,
    render: [u32; 2],
    planes: Vec<ID3D12Resource>,
    rays: Option<([u32; 2], ID3D12Resource)>,
    stamp: ID3D12Resource,
    captured: u64,
}

impl Kept {
    fn new(
        generation: u64,
        render: [u32; 2],
        formats: &[DXGI_FORMAT],
    ) -> Result<Self, &'static str> {
        let host = crate::host::host().ok_or("no host device for the reflection surfaces")?;
        Ok(Self {
            generation,
            render,
            planes: formats
                .iter()
                .map(|&format| guide_texture(render, format))
                .collect::<Result<_, _>>()?,
            rays: None,
            stamp: hit::make_buffer(
                &host.device,
                BIAS_BYTES as u64,
                D3D12_HEAP_TYPE_DEFAULT,
                D3D12_RESOURCE_FLAG_NONE,
                D3D12_RESOURCE_STATE_COMMON,
            )?,
            captured: 0,
        })
    }

    fn serves(&self, generation: u64, render: [u32; 2]) -> bool {
        self.generation == generation && self.render == render
    }

    fn rays(&self) -> Result<([u32; 2], &ID3D12Resource), &'static str> {
        self.rays
            .as_ref()
            .map(|(grid, rays)| (*grid, rays))
            .ok_or("the kept reflection rays are missing")
    }
}

impl Layer {
    fn formats(self) -> &'static [DXGI_FORMAT] {
        match self {
            Self::Water => &[DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R32_FLOAT],
            Self::Glass => &[DXGI_FORMAT_R32G32_UINT],
        }
    }

    fn owned(self) -> [u32; 2] {
        match self {
            Self::Water => [0x2000_0000, 0],
            Self::Glass => [0xa000_0000, 0x8000_0000],
        }
    }

    fn kept(self) -> MutexGuard<'static, Option<Kept>> {
        KEPT[self as usize]
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    fn reserve(self, render: [u32; 2], grid: Option<[u32; 2]>) -> Result<Kept, &'static str> {
        let generation = state::boot_generation();
        let mut slot = self.kept();
        let mut kept = match slot.take() {
            Some(kept) if kept.serves(generation, render) => kept,
            _ => Kept::new(generation, render, self.formats())?,
        };
        if let Some(grid) = grid
            && kept.rays.as_ref().is_none_or(|(size, _)| *size != grid)
        {
            kept.rays = Some((grid, guide_texture(grid, KEPT_RAYS)?));
        }
        *slot = Some(kept.clone());
        Ok(kept)
    }

    fn captured(self, kept: &Kept) {
        if let Some(slot) = self
            .kept()
            .as_mut()
            .filter(|slot| slot.stamp == kept.stamp)
        {
            slot.captured = crate::queue::presented() + 1;
        }
    }

    fn fresh(self, render: [u32; 2]) -> Option<Kept> {
        let generation = state::boot_generation();
        let oldest = crate::queue::presented().saturating_sub(FRESH_FRAMES);
        self.kept()
            .as_ref()
            .filter(|kept| {
                kept.serves(generation, render) && kept.rays.is_some() && kept.captured > oldest
            })
            .cloned()
    }

    fn ring(self) -> Result<&'static hit::MismatchRing, &'static str> {
        let host = crate::host::host().ok_or("no host device for the reflection surfaces")?;
        RINGS[self as usize]
            .get_or_init(|| hit::MismatchRing::new(&host.device))
            .as_ref()
            .map_err(|&why| why)
    }
}

pub(crate) fn prepare() -> Result<(), &'static str> {
    cached_pass(&WATER_PASS, WATER_ROOT, "", WATER_SOURCE)?;
    cached_pass(&GLASS_PASS, GLASS_ROOT, "", GLASS_SOURCE)?;
    cached_pass(&RAYS_PASS, RAYS_ROOT, "", RAYS_SOURCE)?;
    cached_pass(&REPORT_PASS, REPORT_ROOT, "", REPORT_SOURCE)?;
    water::prepare()?;
    glass::prepare()
}

pub(super) fn clear() {
    for layer in LAYERS {
        layer.kept().take();
    }
}

pub(crate) fn capture(
    list: &HostList,
    program: u64,
    render: [u32; 2],
    lookup: Lookup<'_>,
    bias: impl FnOnce() -> Option<ConstantSlice<BIAS_BYTES>>,
) -> Result<(), &'static str> {
    capture_views(
        list,
        program,
        render,
        |slot| surfaces::view_of(list, lookup, slot, Kind::Shader),
        bias,
    )
}

fn capture_views(
    list: &HostList,
    program: u64,
    render: [u32; 2],
    view: impl Fn(Slot) -> Option<TitleView>,
    bias: impl FnOnce() -> Option<ConstantSlice<BIAS_BYTES>>,
) -> Result<(), &'static str> {
    hit::list2(&list.list)?;
    match program {
        state::WATER | state::WATER_SSR => {
            let surface = view(surfaces::WATER_SURFACE).ok_or("the water surface is not bound")?;
            let depth = view(surfaces::WATER_DEPTH).ok_or("the water depth is not bound")?;
            let bias = bias().ok_or("the water roughness bias has no usable backing")?;
            keep_water(list, render, [&surface, &depth], &bias)
        }
        state::WATER_RESOLVE => {
            let distance = view(surfaces::WATER_RAYS).ok_or("the water distance is not bound")?;
            let owners = view(surfaces::WATER_OWNERS).ok_or("the water owners are not bound")?;
            keep_water_rays(list, render, [&distance, &owners])
        }
        state::ALPHA_RESOLVE => {
            let layer = view(surfaces::GLASS_LAYER).ok_or("the glass layer is not bound")?;
            let distance =
                view(surfaces::GLASS_DISTANCE).ok_or("the glass distance is not bound")?;
            let owners = view(surfaces::GLASS_OWNERS).ok_or("the glass owners are not bound")?;
            keep_glass(list, render, &layer, [&distance, &owners])
        }
        _ => Err("the program carries no reflection surface"),
    }
}

fn keep_water(
    list: &HostList,
    render: [u32; 2],
    [surface, depth]: [&TitleView; 2],
    bias: &ConstantSlice<BIAS_BYTES>,
) -> Result<(), &'static str> {
    let kept = Layer::Water.reserve(render, None)?;
    let [surface_out, depth_out] = &kept.planes[..] else {
        return Err("the kept water surface is incomplete");
    };
    let pass = cached_pass(&WATER_PASS, WATER_ROOT, "", WATER_SOURCE)?.plan(
        [
            ReadView::texture(surface.resource(), DXGI_FORMAT_R8G8B8A8_UNORM),
            depth_view(depth.resource(), render)?,
        ],
        [
            WriteView::texture(surface_out, render, DXGI_FORMAT_R8G8B8A8_UNORM)?,
            WriteView::texture(depth_out, render, DXGI_FORMAT_R32_FLOAT)?,
        ],
        render,
        groups(render, 8),
        OutputState::Read,
    )?;
    let requests = [
        Request::read(surface, surfaces::SURFACE_FORMATS, render),
        Request::read(depth, surfaces::DEPTH_FORMATS, render),
    ];
    surfaces::title_reads(list, &requests)?;
    pass.record(list);
    hold(list, &[surface, depth]);
    hit::stamp(list, &kept.stamp, &[SURFACE_AT], |native| {
        carry_bias(list, native, &kept.stamp, bias);
    })?;
    Layer::Water.captured(&kept);
    surfaces::note_captured(true);
    Ok(())
}

fn keep_water_rays(
    list: &HostList,
    render: [u32; 2],
    rays: [&TitleView; 2],
) -> Result<(), &'static str> {
    let grid = surfaces::ray_grid(rays[0].resource(), render, trace_grid(render));
    let kept = Layer::Water.reserve(render, Some(grid))?;
    let pass = rays_plan(Layer::Water, rays, &kept)?;
    surfaces::title_reads(list, &ray_requests(rays, grid))?;
    pass.record(list);
    hold(list, &rays);
    hit::stamp(list, &kept.stamp, &[RAYS_AT], |_| ())
}

fn keep_glass(
    list: &HostList,
    render: [u32; 2],
    layer: &TitleView,
    rays: [&TitleView; 2],
) -> Result<(), &'static str> {
    let grid = surfaces::ray_grid(rays[0].resource(), render, trace_grid(render));
    let kept = Layer::Glass.reserve(render, Some(grid))?;
    let [layer_out] = &kept.planes[..] else {
        return Err("the kept glass layer is incomplete");
    };
    let pass = cached_pass(&GLASS_PASS, GLASS_ROOT, "", GLASS_SOURCE)?.plan(
        [ReadView::texture(layer.resource(), DXGI_FORMAT_R32G32_UINT)],
        [WriteView::texture(layer_out, render, DXGI_FORMAT_R32G32_UINT)?],
        render,
        groups(render, 8),
        OutputState::Read,
    )?;
    let rays_pass = rays_plan(Layer::Glass, rays, &kept)?;
    let [distance, owners] = ray_requests(rays, grid);
    let requests = [
        Request::read(layer, surfaces::LAYER_FORMATS, render),
        distance,
        owners,
    ];
    surfaces::title_reads(list, &requests)?;
    pass.record(list);
    rays_pass.record(list);
    hold(list, &[layer, rays[0], rays[1]]);
    hit::stamp(list, &kept.stamp, &[SURFACE_AT, RAYS_AT], |_| ())?;
    Layer::Glass.captured(&kept);
    surfaces::note_captured(false);
    Ok(())
}

fn hold(list: &HostList, views: &[&TitleView]) {
    for view in views {
        list.hold(Box::new(view.copy().clone()));
    }
}

fn carry_bias(
    list: &HostList,
    native: &ID3D12GraphicsCommandList2,
    stamp: &ID3D12Resource,
    bias: &ConstantSlice<BIAS_BYTES>,
) {
    let at = u64::from(water::BIAS_AT);
    match bias {
        ConstantSlice::Cpu(bytes) => {
            hit::write(native, stamp, at, [word(bytes, water::BIAS_AT as usize)]);
        }
        ConstantSlice::Gpu { buffer, offset } => {
            barriers::card_copy_before(list, Some(buffer), stamp, false);
            unsafe { native.CopyBufferRegion(stamp, at, buffer, offset + at, 4) };
            barriers::card_copy_after(list, Some(buffer), stamp);
            list.keep(buffer);
        }
    }
}

fn ray_requests<'a>([distance, owners]: [&'a TitleView; 2], grid: [u32; 2]) -> [Request<'a>; 2] {
    [
        Request::read(distance, surfaces::RAY_FORMATS, grid),
        Request::read(owners, surfaces::OWNER_FORMATS, grid),
    ]
}

fn rays_plan<'a>(
    layer: Layer,
    [distance, owners]: [&'a TitleView; 2],
    kept: &'a Kept,
) -> Result<Prepared<'a, 2, 1, 4>, &'static str> {
    let (grid, target) = kept.rays()?;
    let [tested, owned] = layer.owned();
    cached_pass(&RAYS_PASS, RAYS_ROOT, "", RAYS_SOURCE)?.plan(
        [
            ReadView::texture(distance.resource(), DXGI_FORMAT_R16G16_FLOAT),
            ReadView::texture(owners.resource(), DXGI_FORMAT_R32_UINT),
        ],
        [WriteView::texture(target, grid, KEPT_RAYS)?],
        [grid[0], grid[1], tested, owned],
        groups(grid, 8),
        OutputState::Read,
    )
}

#[derive(Clone, Copy)]
pub(crate) struct Stamps<'a> {
    pub stamp: &'a ID3D12Resource,
    pub clock: &'a ID3D12Resource,
}

pub(crate) struct Ready {
    kept: [Option<Kept>; 2],
    clock: ID3D12Resource,
}

pub(crate) fn ready(render: [u32; 2]) -> Option<Ready> {
    let kept = LAYERS.map(|layer| layer.fresh(render));
    if kept.iter().all(Option::is_none) {
        return None;
    }
    Some(Ready {
        kept,
        clock: hit::clock().ok()?,
    })
}

impl Ready {
    pub(crate) fn water<'a>(
        &'a self,
        scene_depth: &'a ID3D12Resource,
    ) -> Option<water::Inputs<'a>> {
        let kept = self.kept[Layer::Water as usize].as_ref()?;
        let (grid, distance) = kept.rays().ok()?;
        let [surface, surface_depth] = &kept.planes[..] else {
            return None;
        };
        Some(water::Inputs {
            surface,
            surface_depth,
            scene_depth,
            distance,
            owners: None,
            grid,
            roughness_bias: Constants::Gpu(BufferSlice {
                resource: &kept.stamp,
                offset: 0,
                size: BIAS_BYTES as u32,
            }),
            stamps: Some(self.stamps(kept)),
        })
    }

    pub(crate) fn glass<'a>(
        &'a self,
        scene_depth: &'a ID3D12Resource,
        diffuse_albedo: &'a ID3D12Resource,
    ) -> Option<glass::Inputs<'a>> {
        let kept = self.kept[Layer::Glass as usize].as_ref()?;
        let (grid, distance) = kept.rays().ok()?;
        let [layer] = &kept.planes[..] else {
            return None;
        };
        Some(glass::Inputs {
            layer,
            scene_depth,
            distance,
            owners: None,
            grid,
            diffuse_albedo,
            stamps: Some(self.stamps(kept)),
        })
    }

    fn stamps<'a>(&'a self, kept: &'a Kept) -> Stamps<'a> {
        Stamps {
            stamp: &kept.stamp,
            clock: &self.clock,
        }
    }

    pub(crate) fn report(&self, list: &HostList) -> Result<(), &'static str> {
        for layer in LAYERS {
            let Some(kept) = &self.kept[layer as usize] else {
                continue;
            };
            let Ok(slot) = layer.ring()?.acquire() else {
                continue;
            };
            let Stamps { stamp, clock } = self.stamps(kept);
            cached_pass(&REPORT_PASS, REPORT_ROOT, "", REPORT_SOURCE)?
                .plan(
                    [ReadView::Stamp(stamp), ReadView::Stamp(clock)],
                    [slot.view()],
                    [0],
                    [1, 1],
                    OutputState::Read,
                )?
                .record(list);
            list.after_signal(slot.finish(&list.list, REPORT_SERIAL));
        }
        Ok(())
    }
}

pub(crate) fn poll() {
    for layer in LAYERS {
        let Some(Ok(ring)) = RINGS[layer as usize].get() else {
            continue;
        };
        while let Ok(Some((_, stamp))) = ring.poll(crate::host::capture_completed) {
            let counter = match stamp {
                hit::Stamp::Matched => &LANDED,
                hit::Stamp::Mismatched => &STALE,
            };
            counter[layer as usize].fetch_add(1, Relaxed);
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Counts {
    pub water_landed: u64,
    pub water_stale: u64,
    pub glass_landed: u64,
    pub glass_stale: u64,
}

pub(crate) fn counts() -> Counts {
    let [water_landed, glass_landed] = LAYERS.map(|layer| LANDED[layer as usize].load(Relaxed));
    let [water_stale, glass_stale] = LAYERS.map(|layer| STALE[layer as usize].load(Relaxed));
    Counts {
        water_landed,
        water_stale,
        glass_landed,
        glass_stale,
    }
}

const WATER_SOURCE: &str = r#"
cbuffer Constants : register(b0) {
    uint2 size;
};
Texture2D<float4> surface_in : register(t0);
Texture2D<float> depth_in : register(t1);
RWTexture2D<unorm float4> surface_out : register(u0);
RWTexture2D<float> depth_out : register(u1);

[RootSignature(RS)]
[numthreads(8, 8, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    if (any(id.xy >= size)) return;
    surface_out[id.xy] = surface_in[id.xy];
    depth_out[id.xy] = depth_in[id.xy];
}
"#;

const GLASS_SOURCE: &str = r#"
cbuffer Constants : register(b0) {
    uint2 size;
};
Texture2D<uint2> layer_in : register(t0);
RWTexture2D<uint2> layer_out : register(u0);

[RootSignature(RS)]
[numthreads(8, 8, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    if (any(id.xy >= size)) return;
    layer_out[id.xy] = layer_in[id.xy];
}
"#;

const RAYS_SOURCE: &str = r#"
cbuffer Constants : register(b0) {
    uint2 grid;
    uint tested;
    uint owned;
};
Texture2D<float2> distance_in : register(t0);
Texture2D<uint> owner_in : register(t1);
RWTexture2D<float> rays_out : register(u0);

[RootSignature(RS)]
[numthreads(8, 8, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    if (any(id.xy >= grid)) return;
    uint owner = owner_in[id.xy];
    float distance = distance_in[id.xy].x;
    bool finite = (asuint(distance) & 0x7f800000u) != 0x7f800000u;
    bool traced = owner != 0xffffffffu && (owner & tested) == owned;
    rays_out[id.xy] = traced && finite ? distance : 0.0;
}
"#;

const REPORT_SOURCE: &str = r#"
ByteAddressBuffer stamp : register(t0);
ByteAddressBuffer clock : register(t1);
RWBuffer<uint> stale : register(u0);

[RootSignature(RS)]
[numthreads(1, 1, 1)]
void main() {
    uint now = clock.Load(0);
    stale[0] = stamp.Load(0) == now && stamp.Load(4) == now ? 0u : 1u;
}
"#;

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::host::Host;
    use crate::resource::HostTexture;
    use crate::rrraw::energy::{
        GUIDES_READ,
        tests::{Fixture, READ, bytes_u16, bytes_u32},
    };
    use crate::rrraw::guides::{Targets, tests::camera};

    const RENDER: [u32; 2] = [4, 2];
    const PIXELS: usize = 8;
    const UNTOUCHED: u16 = 0x3555;
    const METRES_2: u16 = 0x4000;
    const METRES_4: u16 = 0x4400;
    const METRES_8: u16 = 0x4800;
    const METRES_16: u16 = 0x4c00;
    const WATER_PIXEL: usize = 0;
    const GLASS_PIXEL: usize = 1;
    const DRY_PIXEL: usize = 3;
    const WET: [u8; 4] = [0xff, 0xf7, 0xbf, 31];
    const PANE: [u32; 2] = [0x0f7f_fbff, 0x3f4c_cccd];

    fn alone(case: &str) -> bool {
        if std::env::var_os(case).is_some() {
            return true;
        }
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", std::thread::current().name().unwrap(), "--nocapture"])
            .env(case, "1")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed;"),
            "{stdout}{}",
            String::from_utf8_lossy(&output.stderr)
        );
        false
    }

    struct Title {
        water_surface: TitleView,
        water_depth: TitleView,
        water_rays: TitleView,
        water_owners: TitleView,
        glass_layer: TitleView,
        glass_rays: TitleView,
        glass_owners: TitleView,
    }

    impl Title {
        fn new(f: &mut Fixture, water: u16, glass: u16) -> Self {
            let layout = D3D12_BARRIER_LAYOUT_SHADER_RESOURCE.0 as u32;
            Self::tracked_as(layout, f, water, glass)
        }

        fn tracked_as(layout: u32, f: &mut Fixture, water: u16, glass: u16) -> Self {
            let mut texture = |format, bytes: Vec<u8>| {
                let texture = f.texture(RENDER, format, bytes.len() / PIXELS, &bytes, READ, false);
                TitleView::of_copy(
                    Arc::new(HostTexture::new_for_test(texture, layout)),
                    Kind::Shader,
                )
            };
            Self {
                water_surface: texture(
                    DXGI_FORMAT_R8G8B8A8_UNORM,
                    [WET, [0; 4], [0; 4], [0; 4]].repeat(2).concat(),
                ),
                water_depth: texture(
                    DXGI_FORMAT_R32_FLOAT,
                    bytes_u32([0.8f32.to_bits(); PIXELS]),
                ),
                water_rays: texture(
                    DXGI_FORMAT_R16G16_FLOAT,
                    bytes_u16([water, 0].repeat(PIXELS)),
                ),
                water_owners: texture(DXGI_FORMAT_R32_UINT, bytes_u32([0x8000_0000; PIXELS])),
                glass_layer: texture(
                    DXGI_FORMAT_R32G32_UINT,
                    bytes_u32([[0; 2], PANE, PANE, [0; 2]].repeat(2).concat()),
                ),
                glass_rays: texture(
                    DXGI_FORMAT_R16G16_FLOAT,
                    bytes_u16([glass, 0].repeat(PIXELS)),
                ),
                glass_owners: texture(DXGI_FORMAT_R32_UINT, bytes_u32([0x8000_0000; PIXELS])),
            }
        }

        fn view(&self, program: u64, slot: Slot) -> Option<TitleView> {
            let view = match (program, slot) {
                (state::WATER, surfaces::WATER_SURFACE) => &self.water_surface,
                (state::WATER, surfaces::WATER_DEPTH) => &self.water_depth,
                (state::WATER_RESOLVE, surfaces::WATER_RAYS) => &self.water_rays,
                (state::WATER_RESOLVE, surfaces::WATER_OWNERS) => &self.water_owners,
                (state::ALPHA_RESOLVE, surfaces::GLASS_LAYER) => &self.glass_layer,
                (state::ALPHA_RESOLVE, surfaces::GLASS_DISTANCE) => &self.glass_rays,
                (state::ALPHA_RESOLVE, surfaces::GLASS_OWNERS) => &self.glass_owners,
                _ => return None,
            };
            Some(view.clone())
        }

        fn capture(&self, list: &HostList, programs: &[u64], bias: &dyn Fn() -> CpuOrCard) {
            for &program in programs {
                capture_views(
                    list,
                    program,
                    RENDER,
                    |slot| self.view(program, slot),
                    || Some(bias()),
                )
                .unwrap();
            }
        }
    }

    type CpuOrCard = ConstantSlice<BIAS_BYTES>;

    const ALL: [u64; 3] = [state::WATER, state::WATER_RESOLVE, state::ALPHA_RESOLVE];

    fn cpu_bias(value: f32) -> CpuOrCard {
        let mut bytes = [0; BIAS_BYTES];
        bytes[water::BIAS_AT as usize..].copy_from_slice(&value.to_le_bytes());
        ConstantSlice::Cpu(bytes)
    }

    struct Scene {
        depth: ID3D12Resource,
        specular: ID3D12Resource,
        normals: ID3D12Resource,
        albedo: ID3D12Resource,
        hit: ID3D12Resource,
    }

    impl Scene {
        fn new(f: &mut Fixture) -> Self {
            let mut guide = |format, words: usize| {
                let bytes = bytes_u16(vec![UNTOUCHED; words * PIXELS]);
                f.texture(RENDER, format, words * 2, &bytes, GUIDES_READ, true)
            };
            let specular = guide(DXGI_FORMAT_R16G16B16A16_FLOAT, 4);
            let normals = guide(DXGI_FORMAT_R16G16B16A16_FLOAT, 4);
            let albedo = guide(DXGI_FORMAT_R16G16B16A16_FLOAT, 4);
            let hit = guide(DXGI_FORMAT_R16_FLOAT, 1);
            let depth = bytes_u32([0.5f32.to_bits(); PIXELS]);
            let depth = f.texture(RENDER, DXGI_FORMAT_R32_FLOAT, 4, &depth, READ, false);
            Self {
                depth,
                specular,
                normals,
                albedo,
                hit,
            }
        }

        fn evaluate(&self, list: &HostList) {
            let ready = ready(RENDER).expect("nothing was kept lately");
            let targets = Targets {
                specular: &self.specular,
                normals: &self.normals,
                hit: &self.hit,
            };
            let water = ready.water(&self.depth).unwrap();
            water::plan(water, targets, RENDER, &camera())
                .unwrap()
                .record(list);
            let glass = ready.glass(&self.depth, &self.albedo).unwrap();
            let reflector = glass::output(RENDER).unwrap();
            glass::plan_into(glass, targets, RENDER, &camera(), &reflector)
                .unwrap()
                .record(list);
            ready.report(list).unwrap();
        }

        fn distances(&self, host: &Host) -> Vec<u16> {
            let f = Fixture::on_device(host.device.clone());
            let read = f.read(&self.hit, 2, GUIDES_READ);
            f.run();
            read.u16_words()
        }

        fn roughness(&self, host: &Host) -> u16 {
            let f = Fixture::on_device(host.device.clone());
            let read = f.read(&self.normals, 8, GUIDES_READ);
            f.run();
            read.u16_words()[WATER_PIXEL * 4 + 3]
        }
    }

    fn present(list: &HostList, frame: u64) {
        hit::present(list, frame).unwrap();
    }

    fn submit(host: &Host, lists: &[&HostList]) {
        for list in lists {
            list.close();
        }
        host.wait_for_t4_test(lists);
        poll();
    }

    fn seen(water_landed: u64, water_stale: u64, glass_landed: u64, glass_stale: u64) -> Counts {
        Counts {
            water_landed,
            water_stale,
            glass_landed,
            glass_stale,
        }
    }

    #[test]
    fn rrraw_kept_surfaces_reach_an_evaluate_recorded_before_them_and_only_in_their_frame() {
        if !alone("LARP_TEST_RR_RAW_KEPT_ORDER") {
            return;
        }
        let host = crate::host::host().unwrap();
        let mut f = Fixture::on_device(host.device.clone());
        let first = Title::new(&mut f, METRES_2, METRES_4);
        let second = Title::new(&mut f, METRES_8, METRES_16);
        let scenes: [Scene; 3] = std::array::from_fn(|_| Scene::new(&mut f));
        f.run();
        assert!(ready(RENDER).is_none());

        let warm = host.new_list().unwrap();
        present(&warm, 1);
        first.capture(&warm, &ALL, &|| cpu_bias(0.0));
        scenes[0].evaluate(&warm);
        submit(host, &[&warm]);
        let distances = scenes[0].distances(host);
        assert_eq!(distances[WATER_PIXEL], METRES_2);
        assert_eq!(distances[GLASS_PIXEL], METRES_4);
        assert_eq!(distances[DRY_PIXEL], UNTOUCHED);
        assert_eq!(counts(), seen(1, 0, 1, 0));

        let evaluate = host.new_list().unwrap();
        scenes[1].evaluate(&evaluate);
        let producer = host.new_list().unwrap();
        present(&producer, 2);
        second.capture(&producer, &ALL, &|| cpu_bias(0.0));
        submit(host, &[&producer, &evaluate]);
        let distances = scenes[1].distances(host);
        assert_eq!(distances[WATER_PIXEL], METRES_8);
        assert_eq!(distances[GLASS_PIXEL], METRES_16);
        assert_eq!(counts(), seen(2, 0, 2, 0));

        let late = host.new_list().unwrap();
        present(&late, 3);
        scenes[2].evaluate(&late);
        submit(host, &[&late]);
        assert_eq!(scenes[2].distances(host), [UNTOUCHED; PIXELS]);
        assert_eq!(counts(), seen(2, 1, 2, 1));

        for _ in 0..=FRESH_FRAMES {
            crate::queue::record_present_for_test();
        }
        assert!(ready(RENDER).is_none(), "a surface gone for long is still read");
    }

    #[test]
    fn rrraw_kept_surfaces_are_copied_whatever_layout_is_known_of_them() {
        if !alone("LARP_TEST_RR_RAW_KEPT_LAYOUT") {
            return;
        }
        let host = crate::host::host().unwrap();
        let mut f = Fixture::on_device(host.device.clone());
        let known = [
            barriers::LAYOUT_UNDEFINED,
            D3D12_BARRIER_LAYOUT_RENDER_TARGET.0 as u32,
        ];
        let titles =
            known.map(|layout| Title::tracked_as(layout, &mut f, METRES_2, METRES_4));
        let scenes: [Scene; 2] = std::array::from_fn(|_| Scene::new(&mut f));
        f.run();

        for ((title, scene), frame) in titles.iter().zip(&scenes).zip(1..) {
            let list = host.new_list().unwrap();
            present(&list, frame);
            title.capture(&list, &ALL, &|| cpu_bias(0.0));
            scene.evaluate(&list);
            submit(host, &[&list]);
            let distances = scene.distances(host);
            assert_eq!(distances[WATER_PIXEL], METRES_2);
            assert_eq!(distances[GLASS_PIXEL], METRES_4);
            assert_eq!(counts(), seen(frame, 0, frame, 0));
        }
    }

    #[test]
    fn rrraw_kept_water_without_the_rays_of_its_frame_binds_no_distance() {
        if !alone("LARP_TEST_RR_RAW_KEPT_RAYS") {
            return;
        }
        let host = crate::host::host().unwrap();
        let mut f = Fixture::on_device(host.device.clone());
        let title = Title::new(&mut f, METRES_2, METRES_4);
        let scenes: [Scene; 2] = std::array::from_fn(|_| Scene::new(&mut f));
        f.run();

        let whole = host.new_list().unwrap();
        present(&whole, 1);
        title.capture(&whole, &ALL, &|| cpu_bias(0.0));
        scenes[0].evaluate(&whole);
        submit(host, &[&whole]);
        assert_eq!(scenes[0].distances(host)[WATER_PIXEL], METRES_2);

        let partial = host.new_list().unwrap();
        present(&partial, 2);
        title.capture(&partial, &[state::WATER], &|| cpu_bias(0.0));
        scenes[1].evaluate(&partial);
        submit(host, &[&partial]);
        let distances = scenes[1].distances(host);
        assert_eq!(distances[WATER_PIXEL], 0);
        assert_eq!(distances[GLASS_PIXEL], UNTOUCHED);
        assert_eq!(counts(), seen(1, 1, 1, 1));
    }

    #[test]
    fn rrraw_kept_water_adds_the_bias_of_the_processor_or_of_the_card() {
        if !alone("LARP_TEST_RR_RAW_KEPT_BIAS") {
            return;
        }
        let host = crate::host::host().unwrap();
        let mut f = Fixture::on_device(host.device.clone());
        let title = Title::new(&mut f, METRES_2, METRES_4);
        let scenes: [Scene; 3] = std::array::from_fn(|_| Scene::new(&mut f));
        let offset = 0x100;
        let bytes = offset + BIAS_BYTES as u64;
        let card = hit::make_buffer(
            &host.device,
            bytes,
            D3D12_HEAP_TYPE_DEFAULT,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_COMMON,
        )
        .unwrap();
        let (upload, mapped) = host
            .upload_buffer(crate::hostmem::Pool::Bind, bytes)
            .unwrap();
        let at = offset + u64::from(water::BIAS_AT);
        unsafe {
            mapped
                .add(at as usize)
                .cast::<u32>()
                .write_unaligned(0.25f32.to_bits());
            f.list.CopyBufferRegion(&card, at, &upload, at, 4);
        }
        f.run();

        let biases: [&dyn Fn() -> CpuOrCard; 3] = [
            &|| cpu_bias(0.0),
            &|| cpu_bias(0.25),
            &|| ConstantSlice::Gpu {
                buffer: card.clone(),
                offset,
            },
        ];
        let roughness: Vec<u16> = biases
            .iter()
            .zip(&scenes)
            .zip(1..)
            .map(|((bias, scene), frame)| {
                let list = host.new_list().unwrap();
                present(&list, frame);
                title.capture(&list, &ALL, bias);
                scene.evaluate(&list);
                submit(host, &[&list]);
                scene.roughness(host)
            })
            .collect();
        assert!((0x37df..=0x37e0).contains(&roughness[0]), "{roughness:x?}");
        assert!((0x39ef..=0x39f0).contains(&roughness[1]), "{roughness:x?}");
        assert_eq!(roughness[2], roughness[1]);
    }
}
