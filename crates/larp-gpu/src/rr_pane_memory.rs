use super::*;
use crate::dlssfg::{Camera, View};

const WORDS: usize = 28;
const REMEMBERED: u32 = 1;
const HAS_HISTORY: u32 = 2;
const SHADE: DXGI_FORMAT = DXGI_FORMAT_R16G16B16A16_FLOAT;
pub(super) const LIVE: (&str, windows::core::PCSTR) = ("rr_pane_memory", s!("steady_pane"));

static PASS: OnceLock<Result<Pass, String>> = OnceLock::new();
static MEMORY: Mutex<Option<Arc<Memory>>> = Mutex::new(None);

struct Memory {
    size: [u32; 2],
    shades: [ID3D12Resource; 2],
    seen: Mutex<Option<(u64, View)>>,
}

pub(super) struct Light<'a> {
    pub(super) radiance: &'a Surface,
    pub(super) exposure: (&'a Surface, DXGI_FORMAT),
    pub(super) spatial: &'a Surface,
    pub(super) history: Option<&'a Surface>,
    pub(super) camera: Option<Camera>,
}

fn switch() -> &'static AtomicBool {
    static ON: OnceLock<AtomicBool> = OnceLock::new();
    ON.get_or_init(|| {
        AtomicBool::new(std::env::var("LARP_RR_GLASS_MEMORY").ok().as_deref().is_none_or(|value| {
            !matches!(value.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no")
        }))
    })
}

pub(super) fn wanted() -> bool {
    switch().load(Relaxed)
}

pub(super) fn want(on: bool) {
    switch().store(on, Relaxed);
}

pub(super) fn prewarm(device: &ID3D12Device) {
    PASS.get_or_init(|| {
        compile_live_pass(device, SOURCE, LIVE.1)
            .inspect_err(|error| tracing::warn!(%error, "RR glass memory: its pass was not made"))
    });
}

fn pass(device: &ID3D12Device) -> Result<Selected<'static, Pass>, &'static str> {
    if let Some(pass) = live_shaders::active().and_then(|live| live.rr(LIVE.0)) {
        return Ok(pass);
    }
    prewarm(device);
    PASS.get().and_then(|pass| pass.as_ref().ok()).map(Selected::Builtin).ok_or("its pass was not made")
}

fn memory(device: &ID3D12Device, size: [u32; 2]) -> Result<Arc<Memory>, &'static str> {
    let mut held = MEMORY.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(memory) = held.as_ref().filter(|memory| memory.size == size) {
        return Ok(memory.clone());
    }
    let shades = [output_as(device, size, SHADE)?, output_as(device, size, SHADE)?];
    Ok(held.insert(Arc::new(Memory { size, shades, seen: Mutex::new(None) })).clone())
}

fn reprojection(now: &View, then: &View) -> [f32; WORDS - 4] {
    let scaled = |row: [f64; 4], by: f64| [row[0] * by, row[1] * by, row[2] * by];
    let rays = [
        scaled(now.to_world[0], 1.0 / now.to_clip[0][0]),
        scaled(now.to_world[1], 1.0 / now.to_clip[1][1]),
        scaled(now.to_world[2], 1.0),
    ];
    let back = [
        scaled(then.to_world[0], then.to_clip[0][0]),
        scaled(then.to_world[1], then.to_clip[1][1]),
        scaled(then.to_world[2], 1.0),
    ];
    let step: [f64; 3] = std::array::from_fn(|k| now.to_world[3][k] - then.to_world[3][k]);
    let moved = back.map(|axis| axis.iter().zip(step).map(|(a, b)| a * b).sum::<f64>());
    let beside = [now.to_clip[3][2], moved[0], moved[1], moved[2], 0.0, 0.0];
    let mut words = [0.0; WORDS - 4];
    for (at, (row, last)) in rays.into_iter().chain(back).zip(beside).enumerate() {
        words[4 * at..4 * at + 4].copy_from_slice(&[row[0], row[1], row[2], last].map(|v| v as f32));
    }
    words
}

pub(super) fn steady(
    list: &HostList,
    device: &ID3D12Device,
    size: [u32; 2],
    light: &Light,
    kept: &Arc<glass::Kept>,
) -> Result<(), &'static str> {
    let camera = light.camera.ok_or("no camera")?;
    let view = View::of_parts(&camera, [camera.near, camera.far], camera.fov_degrees.to_radians(), true).ok_or("the camera has another shape")?;
    let pass = pass(device)?;
    let memory = memory(device, size)?;
    let mut lease = private_heap(device, Table::Reset).map_err(|_| "no descriptors")?;
    let frame = crate::frame::current();
    let before = memory.seen.lock().unwrap_or_else(|e| e.into_inner()).replace((frame, view));
    let then = before.filter(|&(seen, _)| seen + 1 == frame).map(|(_, view)| view);
    let turn = (frame & 1) as usize;
    let extent = size.map(u64::from);
    let wide = |s: &Surface| [s.desc().Width, u64::from(s.desc().Height)];
    let slot = lease.get();
    let inputs = [(light.radiance, DXGI_FORMAT_R11G11B10_FLOAT), light.exposure];
    for (i, (surface, format)) in inputs.into_iter().enumerate() {
        slot.bind(device, i, Some(surface.texture()), format, wide(surface), 0, false, Some(identity(&surface.host)));
        surface.use_on(list, false);
    }
    slot.bind(device, 2, Some(&kept.layer), glass::LAYER_FORMAT, extent, 0, false, Some(identity(kept)));
    slot.bind(device, 3, Some(&kept.hit), DXGI_FORMAT_R32_FLOAT, extent, 0, false, Some(identity(kept)));
    slot.bind(device, 4, Some(&memory.shades[1 - turn]), SHADE, extent, 0, false, Some(identity(&memory)));
    let outputs = [(Some(light.spatial), DXGI_FORMAT_R11G11B10_FLOAT), (light.history, DXGI_FORMAT_R32_UINT)];
    for (i, (surface, format)) in outputs.into_iter().enumerate() {
        let shape = surface.map_or([0; 2], wide);
        slot.bind(device, 5 + i, surface.map(Surface::texture), format, shape, 0, true, surface.map(|s| identity(&s.host)));
        if let Some(surface) = surface {
            surface.use_on(list, true);
        }
    }
    slot.bind(device, 7, Some(&memory.shades[turn]), SHADE, extent, 0, true, Some(identity(&memory)));
    let flags = u32::from(then.is_some()) * REMEMBERED | u32::from(light.history.is_some()) * HAS_HISTORY;
    let mut words = [0u32; WORDS];
    words[..4].copy_from_slice(&[size[0], size[1], flags, depth_bias([view.near, view.far]).to_bits()]);
    words[4..].copy_from_slice(&reprojection(&view, then.as_ref().unwrap_or(&view)).map(f32::to_bits));
    barriers::flush(list);
    list.mark_work();
    list.foreign(|| {
        let written = D3D12_RESOURCE_BARRIER { Type: D3D12_RESOURCE_BARRIER_TYPE_UAV, ..Default::default() };
        // SAFETY: a barrier with no resource waits for every UAV write before it.
        unsafe { list.list().ResourceBarrier(&[written]) };
        glass::dispatch(list, &pass, lease.slot.as_ref().unwrap(), &words, size, &[&memory.shades[turn]]);
    });
    list.hold(Box::new((lease, memory, kept.clone())));
    Ok(())
}

const SOURCE: &str = r#"
#define RS "RootConstants(num32BitConstants=28,b0), DescriptorTable(SRV(t0,numDescriptors=5), UAV(u0,numDescriptors=3)), StaticSampler(s0, filter=FILTER_MIN_MAG_LINEAR_MIP_POINT, addressU=TEXTURE_ADDRESS_CLAMP, addressV=TEXTURE_ADDRESS_CLAMP)"
cbuffer Constants : register(b0) {
    uint2 size; uint flags; float depth_bias;
    float3 ray_x; float depth_scale;
    float3 ray_y; float moved_x;
    float3 ray_z; float moved_y;
    float3 back_x; float moved_z;
    float3 back_y; float unused_y;
    float3 back_z; float unused_z;
};
Texture2D<float3> radiance : register(t0);
Texture2D<float> exposure : register(t1);
Texture2D<uint2> layer_in : register(t2);
Texture2D<float> pane_hit : register(t3);
Texture2D<float4> before : register(t4);
RWTexture2D<float3> spatial : register(u0);
RWTexture2D<uint> history : register(u1);
RWTexture2D<float4> after : register(u2);
SamplerState between : register(s0);

static const float KEPT = 0.9;
static const int AROUND = 2;
static const float PEAK = 48.0;
static const float SKY = 65504.0;
static const float3 LUMINANCE = float3(0.2125, 0.7154, 0.0721);

uint pack_rgb(float3 c) {
    c = min(c, 65408.0);
    float peak = max(asfloat(0x37800000u), max(c.r, max(c.g, c.b)));
    uint b = (asuint(peak) + 0x07804000u) & 0x7f800000u;
    precise float3 biased = c + asfloat(b);
    uint3 m = asuint(biased) & 511u;
    return m.x | (m.y << 9u) | (m.z << 18u) | ((b << 4u) + 0x10000000u);
}

float channel(float c) {
    return isfinite(c) && c >= 0.0 ? c : 0.0;
}

float3 shade(float3 c, float e) {
    c = float3(channel(c.r), channel(c.g), channel(c.b));
    c *= e * min(1.0, PEAK / max(max(c.r, max(c.g, c.b)), 1e-6));
    return c / (1.0 + dot(c, LUMINANCE));
}

bool glass_ray(int2 p) {
    uint2 word = layer_in[p];
    return (word.x & 0xffffffu) != 0u && asfloat(word.y) > 0.0 && pane_hit[p] != 0.0;
}

float2 seen_before(int2 p) {
    float2 ndc = ((float2(p) + 0.5) / float2(size) * 2.0 - 1.0) * float2(1.0, -1.0);
    float3 ray = ray_x * ndc.x + ray_y * ndc.y + ray_z;
    float hit = pane_hit[p] < 0.0 ? SKY : min(pane_hit[p], SKY);
    float3 image = ray * (depth_scale / (asfloat(layer_in[p].y) + depth_bias) + hit / length(ray));
    float3 seen = float3(dot(image, back_x) + moved_x, dot(image, back_y) + moved_y, dot(image, back_z) + moved_z);
    return seen.z > 1e-3 ? seen.xy / seen.z * float2(0.5, -0.5) + 0.5 : -1.0;
}

[RootSignature(RS)]
[numthreads(8,8,1)]
void steady_pane(uint3 id : SV_DispatchThreadID) {
    int2 p = int2(id.xy);
    if (any(id.xy >= size)) return;
    float e = exposure[uint2(0, 0)];
    if (!glass_ray(p) || !isfinite(e) || e <= 0.0) {
        after[p] = 0.0;
        return;
    }
    float3 own = shade(radiance[p], e);
    float3 shown = own;
    [branch] if ((flags & 1u) != 0u) {
        float2 at = seen_before(p);
        float4 past = all(at > 0.0) && all(at < 1.0) ? before.SampleLevel(between, at, 0.0) : 0.0;
        [branch] if (past.a > 0.99) {
            float3 least = own;
            float3 most = own;
            [loop] for (int y = -AROUND; y <= AROUND; ++y) {
                [loop] for (int x = -AROUND; x <= AROUND; ++x) {
                    int2 near = p + int2(x, y);
                    if (any(near < 0) || any(near >= int2(size)) || !glass_ray(near)) continue;
                    float3 other = shade(radiance[near], e);
                    least = min(least, other);
                    most = max(most, other);
                }
            }
            shown = lerp(own, clamp(past.rgb, least, most), KEPT);
        }
    }
    after[p] = float4(shown, 1.0);
    float3 light = shown / (e * max(1.0 - dot(shown, LUMINANCE), 1e-4));
    spatial[p] = light;
    if ((flags & 2u) != 0u) history[p] = pack_rgb(light);
}
"#;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rrdecode::tests::f16_to_f32;

    const SIZE: [u32; 2] = [5, 5];
    const PITCH: usize = 256;
    const PLANE: usize = 2048;
    const FACING: u32 = 2047 | (2047 << 12);

    fn looking(at: [f32; 3], yaw: f32) -> View {
        let (s, c) = yaw.sin_cos();
        let matrix = [[c, s, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [s, -c, 0.0, 0.0], [at[0], at[1], at[2], 1.0]];
        let camera = Camera { matrix, near: 0.05, far: 10000.0, fov_degrees: 50.0, aspect: 16.0 / 9.0 };
        View::of_parts(&camera, [0.05, 10000.0], 50f32.to_radians(), true).unwrap()
    }

    fn screen(view: &View, point: [f64; 3]) -> [f64; 2] {
        let from: [f64; 3] = std::array::from_fn(|k| point[k] - view.to_world[3][k]);
        let along = |axis: usize| (0..3).map(|k| from[k] * view.to_world[axis][k]).sum::<f64>();
        [along(0) * view.to_clip[0][0] / along(2), along(1) * view.to_clip[1][1] / along(2)]
    }

    #[test]
    fn an_image_behind_the_glass_is_found_where_the_last_camera_saw_it() {
        let (now, then) = (looking([4000.0, -900.0, 12.0], 0.3), looking([4000.4, -899.7, 12.1], 0.27));
        let words = reprojection(&now, &then);
        let row = |at: usize| [words[4 * at], words[4 * at + 1], words[4 * at + 2]].map(f64::from);
        for (ndc, depth) in [([0.1, -0.4], 9.0), ([-0.7, 0.2], 60.0), ([0.0, 0.0], 3.0)] {
            let ray: [f64; 3] = std::array::from_fn(|k| row(0)[k] * ndc[0] + row(1)[k] * ndc[1] + row(2)[k]);
            let point = std::array::from_fn(|k| now.to_world[3][k] + ray[k] * depth);
            let [x, y, z]: [f64; 3] = std::array::from_fn(|axis| {
                (0..3).map(|k| ray[k] * depth * row(3 + axis)[k]).sum::<f64>() + f64::from(words[4 * axis + 7])
            });
            let want = screen(&then, point);
            assert!((x / z - want[0]).abs() < 1e-3 && (y / z - want[1]).abs() < 1e-3, "{x} {y} {z} {want:?}");
        }
    }

    fn remembered(radiance: impl Fn(usize, usize) -> f32, past: f32, traced: bool) -> [f32; 2] {
        unsafe {
            let device = crate::host::test_device();
            let source = std::env::var_os("LARP_TEST_PANE_MEMORY").map(|path| std::fs::read_to_string(path).expect("test pane memory shader"));
            let pass = compile_live_pass(&device, source.as_deref().unwrap_or(SOURCE), LIVE.1).unwrap();
            let queue: ID3D12CommandQueue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC::default()).unwrap();
            let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
            let list: ID3D12GraphicsCommandList =
                device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).unwrap();
            let buffer = |heap, state| {
                let mut out: Option<ID3D12Resource> = None;
                let desc = D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                    Width: (8 * PLANE) as u64,
                    Height: 1,
                    DepthOrArraySize: 1,
                    MipLevels: 1,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                    ..Default::default()
                };
                let kind = D3D12_HEAP_PROPERTIES { Type: heap, ..Default::default() };
                device.CreateCommittedResource(&kind, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut out).unwrap();
                out.unwrap()
            };
            let upload = buffer(D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
            let read = buffer(D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST);
            let texture_at = |texture: &ID3D12Resource| D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(texture),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
            };
            let buffer_at = |buffer: &ID3D12Resource, plane: usize, format| D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(buffer),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: (plane * PLANE) as u64,
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Format: format, Width: SIZE[0], Height: SIZE[1], Depth: 1, RowPitch: PITCH as u32 },
                    },
                },
            };
            let mut mapped = std::ptr::null_mut();
            upload.Map(0, None, Some(&mut mapped)).unwrap();
            let filled = |plane: usize, format, word: &dyn Fn(usize, usize) -> Vec<u32>| {
                for y in 0..SIZE[1] as usize {
                    for x in 0..SIZE[0] as usize {
                        let words = word(x, y);
                        let at = mapped.cast::<u8>().add(plane * PLANE + y * PITCH).cast::<u32>().add(x * words.len());
                        std::ptr::copy_nonoverlapping(words.as_ptr(), at, words.len());
                    }
                }
                let texture = output_as(&device, SIZE, format).unwrap();
                let copied = D3D12_RESOURCE_STATE_COPY_DEST;
                list.ResourceBarrier(&[crate::host::transition(&texture, READ, copied)]);
                list.CopyTextureRegion(&texture_at(&texture), 0, 0, 0, &buffer_at(&upload, plane, format), None);
                list.ResourceBarrier(&[crate::host::transition(&texture, copied, READ)]);
                texture
            };
            let float = DXGI_FORMAT_R32_FLOAT;
            let grey = DXGI_FORMAT_R32G32B32A32_FLOAT;
            let hit = if traced { 7f32 } else { 0.0 };
            let textures = [
                (filled(0, grey, &|x, y| [radiance(x, y); 4].map(f32::to_bits).to_vec()), grey),
                (filled(1, float, &|_, _| vec![1f32.to_bits()]), float),
                (filled(2, glass::LAYER_FORMAT, &|_, _| vec![FACING, 0.01f32.to_bits()]), glass::LAYER_FORMAT),
                (filled(3, float, &|_, _| vec![hit.to_bits()]), float),
                (filled(4, grey, &|_, _| [past, past, past, 1.0].map(f32::to_bits).to_vec()), grey),
                (output_as(&device, SIZE, SHADE).unwrap(), SHADE),
                (output_as(&device, SIZE, DXGI_FORMAT_R32_UINT).unwrap(), DXGI_FORMAT_R32_UINT),
                (output_as(&device, SIZE, SHADE).unwrap(), SHADE),
            ];
            let mut lease = private_heap(&device, Table::Reset).unwrap();
            let slot = lease.get();
            for (i, (texture, format)) in textures.iter().enumerate() {
                slot.bind(&device, i, Some(texture), *format, SIZE.map(u64::from), 0, i >= 5, None);
            }
            let view = looking([10.0, 20.0, 3.0], 0.4);
            let mut words = [0u32; WORDS];
            words[..4].copy_from_slice(&[SIZE[0], SIZE[1], REMEMBERED | HAS_HISTORY, depth_bias([view.near, view.far]).to_bits()]);
            words[4..].copy_from_slice(&reprojection(&view, &view).map(f32::to_bits));
            let uav = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
            let source = D3D12_RESOURCE_STATE_COPY_SOURCE;
            let change = |from, to| textures[5..].iter().map(|(texture, _)| crate::host::transition(texture, from, to)).collect::<Vec<_>>();
            list.ResourceBarrier(&change(READ, uav));
            list.SetDescriptorHeaps(&[Some(slot.heap.clone())]);
            list.SetComputeRootSignature(&pass.root);
            list.SetPipelineState(&pass.pso);
            list.SetComputeRoot32BitConstants(0, words.len() as u32, words.as_ptr().cast(), 0);
            list.SetComputeRootDescriptorTable(1, slot.gpu);
            list.Dispatch(1, 1, 1);
            list.ResourceBarrier(&change(uav, source));
            for (plane, (texture, format)) in [&textures[5], &textures[7]].into_iter().enumerate() {
                list.CopyTextureRegion(&buffer_at(&read, plane, *format), 0, 0, 0, &texture_at(texture), None);
            }
            upload.Unmap(0, None);
            list.Close().unwrap();
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            queue.ExecuteCommandLists(&[Some(list.cast().unwrap())]);
            queue.Signal(&fence, 1).unwrap();
            let end = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while fence.GetCompletedValue() == 0 {
                assert!(std::time::Instant::now() < end);
                std::thread::yield_now();
            }
            device.GetDeviceRemovedReason().unwrap();
            drop(lease);
            read.Map(0, None, Some(&mut mapped)).unwrap();
            let got = [(0, 1), (1, 3)].map(|(plane, channel)| {
                f16_to_f32(mapped.cast::<u8>().add(plane * PLANE + 2 * PITCH).cast::<u16>().add(2 * 4 + channel).read())
            });
            read.Unmap(0, None);
            got
        }
    }

    #[test]
    fn a_leaf_edge_in_the_glass_keeps_most_of_what_it_showed_on_d3d12() {
        let [light, valid] = remembered(|x, _| if x == 2 { 4.0 } else { 0.0 }, 0.4, true);
        let shown = 0.1 * 0.8 + 0.9 * 0.4;
        assert!((light - shown / (1.0 - shown)).abs() < 0.03, "{light}");
        assert_eq!(valid, 1.0);
    }

    #[test]
    fn an_edge_two_pixels_away_is_still_remembered_on_d3d12() {
        let [light, _] = remembered(|x, _| if x == 0 { 4.0 } else { 0.0 }, 0.4, true);
        let shown = 0.9 * 0.4;
        assert!((light - shown / (1.0 - shown)).abs() < 0.03, "{light}");
    }

    #[test]
    fn an_even_reflection_drops_what_is_no_longer_there_on_d3d12() {
        let [light, _] = remembered(|_, _| 1.0, 0.95, true);
        assert!((light - 1.0).abs() < 0.03, "{light}");
    }

    #[test]
    fn glass_without_a_ray_is_left_as_it_was_and_forgotten_on_d3d12() {
        assert_eq!(remembered(|_, _| 1.0, 0.5, false), [0.0, 0.0]);
    }
}
